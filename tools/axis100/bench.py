"""Axis100 开发集：同题裸网、树与独立基线；逐串撤锁复验，费用与成绩分列。"""

import argparse
from collections import Counter
from datetime import UTC, datetime
import gzip
import json
from pathlib import Path
from statistics import fmean, median
import shutil
import subprocess
import sys
from time import perf_counter

import bridge
import axis
from axis100 import ROOT, CheckedKernel, budgets, load_policy, options, setup, sha
from encode import InvalidView, invalid_view
from engine import Kernel
from evaluate import _digest, _outcome, _recheck, _write
from pricing import price
from search import _rank, _UNRESOLVED


B15 = ROOT / 'examples/axis-search/model.npz'
B15_SHA = '9a7f0a57721cd2df2ee62bc96d23b8a64cb254e9f756a3c5e58afdc41026cc31'
ARMS = ('model_bare', 'model_tree', 'model_nofocus', 'small_bare', 'small_tree', 'initial_bare',
        'b15_bare', 'b15_tree', 'uniform', 'beam', 'model_guided', 'small_guided', 'uniform_guided')
DEV_BUDGET = dict(seed=480, depth=32, cap=12, verify_cap=128, top=3, focus_limit=2, simulations=4, batch_size=8,
                  wall=2., probes=128)
STATES = ('pass', 'unknown', 'fail', 'no_axis', 'invalid_view', 'error', 'timeout')
COSTS = ('seconds', 'probes', 'chances', 'verified', 'kernel_seconds', 'inference_seconds',
         'encode_seconds', 'audit_seconds', 'audit_chances', 'focus_offered', 'focus_visits', 'focus_chosen')


def arguments(argv=None):
    cli = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.ArgumentDefaultsHelpFormatter)
    budgets(cli)
    cli.add_argument('--model', type=Path, help='本代 .pt，可为任一规模')
    cli.add_argument('--small', type=Path, help='另列小模型 .pt')
    cli.add_argument('--initial', type=Path, help='从零训练前 .pt')
    cli.add_argument('--arms', choices=ARMS, nargs='+', default=['model_bare', 'model_tree'])
    cli.add_argument('--limit', type=axis.natural, help='开发集前 N 题快筛，不晋级')
    cli.add_argument('--width', type=axis.natural, default=2, help='无网束搜索宽度')
    cli.add_argument('--verify-limit', type=axis.natural, default=16, help='无网束搜索冷验串数上限')
    cli.add_argument('--wall', type=axis.finite, default=DEV_BUDGET['wall'], help='另计每题给定墙钟秒数内已完成冷验的候选')
    cli.add_argument('--probes', type=axis.natural, default=DEV_BUDGET['probes'], help='另计每题给定探针数内已完成冷验的候选')
    args = cli.parse_args(argv)
    if args.out.exists():
        cli.error(f'拒绝覆盖已有路径：{args.out}')
    if (not all((args.simulations, args.depth, args.top, args.batch_size, args.width, args.verify_limit))
            or args.limit == 0 or args.probes == 0 or args.wall is not None and args.wall <= 0):
        cli.error('模拟数、深度、束宽、批量、保留数、冷验条数与额外限额须为正')
    if len(set(args.arms)) != len(args.arms):
        cli.error('重复评测臂')
    for key in ('model', 'small', 'initial'):
        if any(a.startswith(key + '_') for a in args.arms) and not getattr(args, key):
            cli.error(f'缺少 --{key} 权重')
    return args


def _stamp():
    return datetime.now(UTC).isoformat()


def _models(args):
    paths = {}
    for arm in args.arms:
        key = arm.split('_')[0]
        if key == 'b15':
            if sha(B15) != B15_SHA:
                raise ValueError('独立 B15 权重摘要不匹配')
            paths[key] = B15
        elif key not in ('beam', 'uniform'):
            paths[key] = getattr(args, key)
    return paths


def _load(paths, device):
    policies = {}
    for key, path in paths.items():
        if key == 'b15':
            from model import Policy
            policies[key] = Policy.load(path)
        else:
            policies[key] = load_policy(path, device)
            if key == 'small' and policies[key].size != 'small':
                raise ValueError('--small 须为真实小模型')
            if key == 'initial' and policies[key].steps != 0:
                raise ValueError('--initial 不是初始模型')
    return policies


def _sources(arms):
    source = Path(__file__).resolve().parent
    files = [source / f'{name}.py' for name in ('axis100', 'bench', 'bridge', 'encode', 'net', 'tree', 'pins',
                                              'records', 'roster')]
    files += [bridge.AXIS / f'{name}.py' for name in ('axis', 'beam', 'model', 'search', 'engine', 'evaluate',
                                                     'focus', 'pricing', 'display', 'dataset')]
    if any(a.endswith('_guided') for a in arms):
        files.append(source / 'guided.py')
    return {p.relative_to(ROOT).as_posix(): sha(p) for p in files}


def _task_meta(tasks):
    return [{**{k: v for k, v in t.items() if k != 'config'}, 'config_sha256': _digest(t['config'])} for t in tasks]


def _manifest(args, tasks, paths):
    revision = None
    if (args.data / '.git').exists():
        revision = subprocess.check_output(['git', '-C', args.data, 'rev-parse', 'HEAD'], text=True).strip()
    return dict(started=_stamp(), command=sys.argv, args={k: str(v) if isinstance(v, Path) else v
                for k, v in vars(args).items()}, data_revision=revision, exe_sha256=sha(args.exe),
                models={k: {'path': str(p), 'sha256': sha(p)} for k, p in paths.items()},
                source=_sources(args.arms), tasks_sha256=_digest(tasks), tasks=_task_meta(tasks))


class Meter:
    """At the next probe boundary the previous synchronous cold result is priced, not just returned."""

    def __init__(self, kernel):
        self.kernel = kernel
        self.load = kernel.load
        self.cost = Counter()
        self.cold = []
        self.start = perf_counter()

    def finish(self):
        elapsed = perf_counter() - self.start
        if self.cold and 'seconds' not in self.cold[-1]:
            self.cold[-1]['seconds'] = elapsed
        return elapsed

    def probe(self, buttons, *, cap=128, focus=(), detail=True, cold=False):
        self.finish()
        if cold and focus:
            raise RuntimeError('冷验仍有临时锁')
        try:
            frame = self.kernel.probe(buttons, cap=cap, focus=focus, detail=detail, cold=cold)
        except InvalidView:
            self.charge(self.kernel.invalid['frame'], cold)
            raise
        self.charge(frame, cold)
        if cold:
            self.cold.append(dict(buttons=buttons, cap=cap, probes=self.cost['probes'],
                                  frame={k: frame[k] for k in ('rows', 'points', 'windows', 'stats')}))
        return frame

    def charge(self, frame, cold):
        self.cost.update(probes=1, verified=int(cold), kernel_seconds=frame['stats']['seconds'])
        for key in ('chances', 'submitted', 'resumed', 'replayed'):
            self.cost[key] += frame['stats'][key]


def _solve(args, task, arm, policy, meter):
    kwargs = options(args)
    if arm.endswith('_bare'):
        kwargs['simulations'] = 0
    if arm == 'model_nofocus':
        kwargs['focus_limit'] = 0
    if arm == 'beam':
        import beam
        return beam.solve(meter, task['config'], task['target'], width=args.width, verify_limit=args.verify_limit,
                          **{k: kwargs[k] for k in ('depth', 'cap', 'verify_cap', 'top', 'seed')})
    if arm.startswith('b15_'):
        import search
        del kwargs['batch_size']
        solve = search.solve
    elif arm.endswith('_guided'):
        from guided import solve
    else:
        from tree import solve
    return solve(meter, task['config'], task['target'], policy, **kwargs)


def _cold_axes(meter, target, cap):
    candidates = {}
    for item in meter.cold:
        if item['cap'] != cap:
            raise RuntimeError('候选冷验分裂预算不一致')
        frame = item['frame']
        statuses = {r['status'] for r in frame['rows']}
        if 'off_focus' in statuses:
            raise RuntimeError('无锁冷验有 off_focus')
        if 'menu' in statuses and 'win' not in statuses and statuses.isdisjoint(_UNRESOLVED):
            continue
        buttons = item['buttons']
        key = _digest(buttons)
        if key not in candidates:
            candidates[key] = dict(buttons=buttons, windows=frame['windows'], price=price(frame, target),
                                   completed=dict(seconds=item['seconds'], probes=item['probes']))
    return candidates


class _Audit:
    def __init__(self, kernel, folder):
        self.kernel = kernel
        self.load = kernel.load
        self.folder = folder
        self.count = 0
        self.chances = 0

    def probe(self, *args, **kwargs):
        try:
            frame = self.kernel.probe(*args, **kwargs)
        except InvalidView:
            self.chances += self.kernel.invalid['frame']['stats']['chances']
            raise
        self.chances += frame['stats']['chances']
        if any(r['status'] == 'off_focus' for r in frame['rows']):
            raise RuntimeError('独立无锁复核有 off_focus')
        with gzip.open(self.folder / f'{self.count:03d}.cold.json.gz', 'xt', encoding='utf-8', compresslevel=1) as f:
            json.dump({k: frame[k] for k in ('rows', 'points', 'windows', 'stats')}, f, ensure_ascii=False,
                      allow_nan=False, separators=(',', ':'))
        self.count += 1
        return frame


def _visible(buttons):
    return _digest([(b['step']['command'], b['binding']) for b in buttons])


def _outcomes(axes):
    row = _outcome(axes)
    first = axes[0] if axes else None
    row.update(first_sha256=None, first_inputs=None, p_error_min=None, p_error_max=None,
               first_has_unknown=None, first_unknown_by_status=None)
    if first:
        q = first['price']
        row.update(first_sha256=_digest(first['buttons']), first_inputs=_visible(first['buttons']),
                   first_has_unknown=q['has_unknown'], first_unknown_by_status=q['unknown_by_status'])
        if first.get('prediction') is not None:
            p = first['prediction']['p']
            row['p_error_min'] = max(q['low'] - p, p - q['high'], 0.)
            row['p_error_max'] = max(abs(q['low'] - p), abs(q['high'] - p))
    return row


def _audit(args, kernel, folder, meter, report):
    axes = report['axes']
    candidates = _cold_axes(meter, report['target'], args.verify_cap)
    retained = {_digest(a['buttons']): a for a in axes}
    if len(axes) > args.top or len(retained) != len(axes) or not retained.keys() <= candidates.keys():
        raise RuntimeError('留存候选超额、重复或未完成无锁冷验')
    for key, item in retained.items():
        if any(item[k] != candidates[key][k] for k in ('windows', 'price')):
            raise RuntimeError('原始冷帧与报告价格或时间窗不一致')
    selected = report['stats'].get('selected')
    if selected:
        key = selected['buttons_sha256']
        if key not in candidates or any(selected[k] != candidates[key]['price'][k] for k in ('low', 'high', 'av', 'status')):
            raise RuntimeError('实选价格不属于同一冷验串')
        retained.setdefault(key, candidates[key])
    bounded = {}
    for unit, limit in [('seconds', args.wall), ('probes', args.probes)]:
        if limit is None:
            continue
        eligible = [a for a in candidates.values() if a['completed'][unit] <= limit]
        top = sorted(eligible, key=_rank)[:args.top]
        keys = [_digest(a['buttons']) for a in top]
        bounded[unit] = dict(limit=limit, keys=keys, **_outcomes(top))
        for key, item in zip(keys, top):
            retained.setdefault(key, item)
    audit = _recheck(kernel, {**report, 'axes': list(retained.values())}, args.verify_cap)
    for key, row in zip(retained, audit, strict=True):
        row['completed'] = candidates[key]['completed']
        row['buttons'] = retained[key]['buttons']
    _write(folder / 'audit.json', audit)
    if bounded:
        _write(folder / 'frontier.json', {key: dict(completed=item['completed'], price=item['price'],
               buttons=item['buttons']) for key, item in candidates.items()})
    return audit, bounded


def _trial(args, kernel, task, arm, policy):
    folder = args.out / task['name'] / arm
    folder.mkdir(parents=True)
    row = dict(task=task['name'], team=task['team'], stratum=task['stratum'], split=task['split'], arm=arm,
               carry=task['config']['avatars'][0]['id'] if task['config'].get('avatars') else None,
               config_sha256=_digest(task['config']), target=task['target'], **_outcomes([]))
    checked = CheckedKernel(kernel)
    meter = Meter(checked)
    auditor = _Audit(checked, folder)
    try:
        report = _solve(args, task, arm, policy, meter)
        row['seconds'] = meter.finish()
        if report['config'] != task['config'] or report['target'] != task['target'] or report['condition'] is not None:
            raise RuntimeError('搜索改变了评测输入')
        stats = report['stats']
        for key in ('probes', 'chances', 'verified'):
            if meter.cost[key] != stats[key]:
                raise RuntimeError(f'物理探测计数不一致: {key}')
        if arm.endswith('_bare'):
            if stats['simulations'] or len(report['axes']) > 1:
                raise RuntimeError('裸网不是单走')
            if not arm.startswith('b15_') and any(t['prior'] != t['max_prior'] or t['visits'] is not None
                                                  for t in stats['trace']):
                raise RuntimeError('裸网不是无树 argmax')
            for item in report['axes']:
                if (stats['selected']['buttons_sha256'] != _digest(item['buttons'])
                        or item.get('prediction') != stats['root_prediction']):
                    raise RuntimeError('裸网预测未与实际同串配对')
        elif any(a.get('prediction') is not None for a in report['axes']):
            raise RuntimeError('不能把根预测当作树搜索候选的同串标签')
        _write(folder / 'report.json', report)
        report = axis.read_json(folder / 'report.json')
        start = perf_counter()
        audit, bounded = _audit(args, auditor, folder, meter, report)
        row.update(audit_seconds=perf_counter() - start, audit_chances=sum(a['stats']['chances'] for a in audit),
                   audited=len(audit), bounded=bounded, selected=stats.get('selected'), **_outcomes(report['axes']))
        row.update({k: stats[k] for k in COSTS if k in stats and k not in ('seconds', 'kernel_seconds')})
    except InvalidView as exc:
        if checked.invalid is None:
            raise
        phase = 'audit' if 'seconds' in row else 'search'
        if phase == 'audit':
            row.update(audit_seconds=perf_counter() - start, audit_chances=auditor.chances, audited=auditor.count)
        row.setdefault('seconds', meter.finish())
        row.update(first='invalid_view', any='invalid_view', phase=phase, error=str(exc))
        _write(folder / 'invalid_view.json', dict(task=task['name'], config=task['config'], phase=phase, **checked.invalid))
    except (ValueError, RuntimeError, ArithmeticError) as exc:
        row.setdefault('seconds', meter.finish())
        row.update(first='error', any='error', error=f'{type(exc).__name__}: {exc}')
    row.update(meter.cost)
    row['receipts'] = {p.name: sha(p) for p in folder.iterdir() if p.is_file()}
    _write(folder / 'row.json', row)
    return row


def _mean(numbers):
    values = [v for v in numbers if v is not None]
    return dict(n=len(values), mean=fmean(values) if values else None)


def _aggregate(rows, best):
    result = dict(n=len(rows), teams=len({r['team'] for r in rows}), configs=len({r['config_sha256'] for r in rows}),
                  carries=len({r['carry'] for r in rows}), median_seconds=median(r['seconds'] for r in rows))
    for name in ('first', 'any'):
        counts = Counter(r[name] for r in rows)
        result[name] = {s: counts[s] for s in STATES}
    for key in (*COSTS, 'qualified_axes', 'qualified_inputs', 'audited'):
        measured = [r[key] for r in rows if key in r]
        result[key] = sum(measured) if measured else None
        if key in ('inference_seconds', 'encode_seconds'):
            result[key + '_n'] = len(measured)
    result['covered'] = sum(r['first_sha256'] is not None for r in rows)
    result['inputs_per_second'] = result['qualified_inputs'] / result['seconds'] if result['seconds'] else None
    result['unresolved_first'] = sum(bool(r['first_has_unknown']) for r in rows)
    for key in ('earliest_certified_av', 'p_abs_error', 'av_abs_error', 'p_error_min', 'p_error_max'):
        result[key] = _mean(r[key] for r in rows)
    regrets = [r['earliest_certified_av'] - best[r['task']] for r in rows if r['any'] == 'pass']
    result['regret'] = dict(total=sum(regrets), missed=sum(r['any'] != 'pass' and r['task'] in best for r in rows),
                            **_mean(regrets))
    return result


def _best(rows):
    best = {}
    for row in rows:
        if row['any'] == 'pass':
            key = row['task']
            best[key] = min(best.get(key, float('inf')), row['earliest_certified_av'])
    return best


def summarize(rows):
    best = _best(rows)
    groups = {}
    for row in rows:
        strata = ['all', row['stratum']]
        if row['stratum'] in ('combo', 'carry'):
            strata.append('transfer')
        for s in strata:
            groups.setdefault(s, {}).setdefault(row['arm'], []).append(row)
    return {s: {a: _aggregate(group, best) for a, group in arms.items()} for s, arms in groups.items()}


def _paired(rows):
    excluded = sorted({r['task'] for r in rows if r['any'] == 'invalid_view'})
    clean = [r for r in rows if r['task'] not in excluded]
    return dict(excluded=excluded, n=len({r['task'] for r in clean}), groups=summarize(clean))


def _bounded(rows, args):
    result = {}
    for unit, limit in [('seconds', args.wall), ('probes', args.probes)]:
        if limit is None:
            continue
        arms = {}
        for row in rows:
            item = row.get('bounded', {}).get(unit)
            arms.setdefault(row['arm'], []).append(item or row)
        result[unit] = dict(limit=limit, arms={a: dict(n=len(items), any=dict(Counter(i['any'] for i in items)),
            qualified_axes=sum(i['qualified_axes'] for i in items), qualified_inputs=sum(i['qualified_inputs'] for i in items))
            for a, items in arms.items()})
    return result


def evaluate(args, tasks):
    started = perf_counter()
    setup(args.data)
    if not tasks or len({t['name'] for t in tasks}) != len(tasks):
        raise ValueError('清单为空或重复任务')
    if any(t['split'] != 'dev' or Path(t['name']).name != t['name'] or t['name'] in ('', '.', '..') for t in tasks):
        raise ValueError('开发评测禁止其他集合或路径名')
    paths = _models(args)
    manifest = _manifest(args, tasks, paths)
    args.out.mkdir(parents=True)
    _write(args.out / 'run.json', manifest)
    archive = args.out / 'source'
    archive.mkdir()
    for path, expected in manifest['source'].items():
        if path.startswith('tools/axis100/'):
            copy = archive / Path(path).name
            shutil.copyfile(ROOT / path, copy)
            if sha(copy) != expected:
                raise RuntimeError('评测源码归档与锁定版本不一致')
    load_started = perf_counter()
    policies = _load(paths, args.device)
    model_seconds = perf_counter() - load_started
    info = {k: {name: getattr(p, name) for name in ('n_params', 'steps', 'device', 'size')}
            for k, p in policies.items() if k != 'b15'}
    rows = []
    index_started = perf_counter()
    with Kernel(exe=args.exe, data=args.data) as kernel:
        kernel.load(tasks[0]['config'])
        index_seconds = perf_counter() - index_started
        for task in tasks:
            for arm in args.arms:
                row = _trial(args, kernel, task, arm, policies.get(arm.split('_')[0]))
                rows.append(row)
                print(row['task'], arm, row['any'], f"{row['seconds']:.3f}s", row.get('error', ''), flush=True)
    if manifest['source'] != _sources(args.arms) or any(sha(p) != manifest['models'][k]['sha256'] for k, p in paths.items()):
        raise RuntimeError('评测期间程序或权重变化，不得晋级')
    result = dict(finished=_stamp(), run_sha256=sha(args.out / 'run.json'), wall_seconds=perf_counter() - started,
                  model_seconds=model_seconds, index_seconds=index_seconds, models=info, groups=summarize(rows),
                  bounded=_bounded(rows, args), paired_valid=_paired(rows), trials=rows)
    _write(args.out / 'summary.json', result)
    return result


def _promotion_row(folder, task, arm, row):
    trial = folder / task['name'] / arm
    if (row != axis.read_json(trial / 'row.json') or row['any'] in ('error', 'timeout') or
            row['receipts'] != {p.name: sha(p) for p in trial.iterdir() if p.is_file() and p.name != 'row.json'}):
        raise ValueError('评测有错误、超时或收据不完整')
    if row['any'] == 'invalid_view':
        evidence = axis.read_json(trial / 'invalid_view.json')
        empty = dict(_outcomes([]), any='invalid_view', first='invalid_view')
        expected = dict(task=task['name'], arm=arm, split='dev', stratum=task['stratum'], team=task['team'],
                        config_sha256=_digest(task['config']), target=task['target'], **empty)
        if (any(row[k] != v for k, v in expected.items()) or evidence['config'] != task['config']
                or evidence['task'] != row['task'] or evidence['phase'] != row['phase']
                or not invalid_view(evidence['frame']) or row['probes'] < 1):
            raise ValueError('异常视图隔离证据不一致')
        return
    report = axis.read_json(trial / 'report.json')
    audit = axis.read_json(trial / 'audit.json')
    stats = report['stats']
    expected = dict(task=task['name'], arm=arm, split='dev', stratum=task['stratum'], team=task['team'],
                    config_sha256=_digest(task['config']), target=task['target'], probes=stats['probes'],
                    **_outcomes(report['axes']))
    if (any(row[k] != v for k, v in expected.items()) or report['config'] != task['config']
            or report['target'] != task['target'] or report['condition'] is not None
            or stats['train'] or stats.get('method', 'tree') != 'tree'):
        raise ValueError('与锁定题目、策略或成绩不一致')
    for key, value in DEV_BUDGET.items():
        if key in ('wall', 'probes'):
            continue
        if stats[key] != (0 if arm.endswith('_bare') and key == 'simulations' else value):
            raise ValueError('实际搜索预算漂移')
    if len(audit) != row['audited'] or len(audit) < len(report['axes']):
        raise ValueError('缺少独立冷验')
    for i, item in enumerate(report['axes']):
        if _digest(axis.check_buttons(item['buttons'])) != audit[i]['buttons_sha256']:
            raise ValueError('冷验按键不匹配')
        with gzip.open(trial / f'{i:03d}.cold.json.gz', 'rt', encoding='utf-8') as stream:
            frame = json.load(stream)
        if (price(frame, task['target']) != item['price'] or audit[i]['price'] != item['price']
                or frame['windows'] != item['windows'] or audit[i]['buttons'] != item['buttons']
                or any(r['status'] == 'off_focus' for r in frame['rows'])):
            raise ValueError('冷验证据不一致')


def _candidate(folder, tasks):
    run = axis.read_json(folder / 'run.json')
    result = axis.read_json(folder / 'summary.json')
    args = run['args']
    if (args['limit'] is not None or len(tasks) != 24 or run['tasks_sha256'] != _digest(tasks)
            or run['tasks'] != _task_meta(tasks) or any(args[k] != v for k, v in DEV_BUDGET.items())
            or run['data_revision'] != 'dde48a7383175f4f12782d145f57c3054d3a5c93'
            or run['exe_sha256'] != 'd5fb938193c23907a99e28273a963f8cfa6bf479d5bcbb7e89b3a1e9d4f06ab9'
            or run['source'] != _sources(args['arms']) or result['run_sha256'] != sha(folder / 'run.json')):
        raise ValueError('非完整锁定开发集、预算或程序版本漂移')
    if args['arms'] != ['model_bare', 'model_tree']:
        raise ValueError('晋级须为专用的裸网 + T1 双榜')
    path = Path(args['model'])
    training = axis.read_json(path.parent / 'summary.json')
    policy = result['models']['model']
    if (path.name != 'last.pt' or policy['steps'] <= 0 or training['last_sha256'] != sha(path)
            or run['models']['model'] != dict(path=str(path), sha256=training['last_sha256'])
            or training['steps'] != policy['steps'] or training['size'] != policy['size']
            or training['parameters'] != policy['n_params'] or args['device'] != policy['device']
            or training['net_sha256'] != run['source']['tools/axis100/net.py']
            or training['schema']['encoder'] != run['source']['tools/axis100/encode.py']
            or training['events_sha256'] != sha(path.parent / 'events.jsonl')):
        raise ValueError('权重、训练版本或身份不一致')
    end = datetime.fromisoformat(training['end'])
    if not datetime.fromisoformat(training['utc']) < end <= datetime.fromisoformat(run['started']):
        raise ValueError('训练顺序不可信')
    rows = result['trials']
    for (task, arm), row in zip(((t, a) for t in tasks for a in args['arms']), rows, strict=True):
        _promotion_row(folder, task, arm, row)
    return dict(folder=str(folder), model=str(path), sha256=training['last_sha256'], trained=end.isoformat(),
                summary_sha256=sha(folder / 'summary.json'), training_sha256=sha(path.parent / 'summary.json'),
                device=policy['device'], n_params=policy['n_params'], rows=rows)


def _rank_candidates(entries):
    if (len({e['sha256'] for e in entries}) != len(entries) or len({e['device'] for e in entries}) != 1
            or len({e['trained'] for e in entries}) != len(entries)):
        raise ValueError('候选重复、时序不唯一或设备不一致')
    best = _best(r for e in entries for r in e['rows'])
    ranking = []
    for entry in sorted(entries, key=lambda e: datetime.fromisoformat(e['trained'])):
        rows = entry['rows']
        dual = {}
        for method in ('bare', 'tree'):
            trials = [r for r in rows if r['arm'] == 'model_' + method]
            passed = [r for r in trials if r['any'] == 'pass']
            dual[method] = dict(n=len(trials), passed=len(passed),
                transfer=sum(r['stratum'] in ('combo', 'carry') for r in passed),
                inputs=sum(min(r['qualified_inputs'], 3) for r in passed),
                regret=sum(r['earliest_certified_av'] - best[r['task']] for r in passed),
                probes=sum(r['probes'] for r in trials))
        b, t = dual['bare'], dual['tree']
        score = [2*t['transfer'] + b['transfer'], t['passed'], b['passed'], t['inputs'],
                 -(b['regret'] + t['regret']), -(b['probes'] + t['probes'])]
        single = [b['transfer'], b['passed'], -b['regret'], -b['probes']]
        ranking.append(dict(**{k: v for k, v in entry.items() if k != 'rows'}, **dual, score=score, bare_score=single))
    return dict(best_av=best, candidates=ranking,
                promoted=max(ranking, key=lambda x: x['score'])['sha256'],
                bare_champion=max(ranking, key=lambda x: x['bare_score'])['sha256'])


def _promote(argv):
    from roster import load_split
    cli = argparse.ArgumentParser(description='完整开发集、相同预算和版本的候选晋级；按训练完成时间留旧')
    cli.add_argument('runs', nargs='+', type=Path, help='专用双榜评测目录，非训练目录')
    cli.add_argument('--out', required=True, type=Path)
    args = cli.parse_args(argv)
    if args.out.exists():
        cli.error(f'拒绝覆盖已有路径：{args.out}')
    tasks = load_split('dev')
    ranked = _rank_candidates([_candidate(folder, tasks) for folder in args.runs])
    args.out.mkdir(parents=True)
    _write(args.out / 'promotion.json', ranked)
    print(json.dumps(ranked, ensure_ascii=False, allow_nan=False))


def main(argv=None):
    argv = sys.argv[1:] if argv is None else argv
    if argv and argv[0] == 'promote':
        return _promote(argv[1:])
    args = arguments(argv)
    from roster import load_split
    tasks = load_split('dev')
    if args.limit and args.limit > len(tasks):
        raise ValueError('快筛超出开发集')
    result = evaluate(args, tasks[:args.limit])
    if any(r['any'] == 'error' for r in result['trials']):
        raise SystemExit('存在评测错误，保留分母，不得晋级')


if __name__ == '__main__':
    main()
