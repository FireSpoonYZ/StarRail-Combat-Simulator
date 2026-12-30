"""Collect real, train-only trajectories from empty prefixes; one resident kernel per run."""

import argparse
from collections import Counter, defaultdict
from datetime import datetime, timezone
import gzip
from hashlib import file_digest, sha256
import json
import math
import os
from pathlib import Path
import random
import sys
from time import perf_counter

import bridge
from beam import _Prefix, _menus, _observe, _pins, _trim
from engine import Kernel
from pricing import price
from search import _buttons, _key, _normalize, _UNRESOLVED
from records import digest, labels, record_key, write_record


def _order(tasks):
    """Round-robin before slicing so an offset is a reproducible restart point."""
    by_team = defaultdict(list)
    for task in tasks:
        if task['split'] != 'train':
            raise ValueError('rollouts require the train manifest')
        by_team[task['team']].append(task)
    return [rows[i] for i in range(max(map(len, by_team.values()))) for rows in by_team.values() if i < len(rows)]


def _trajectory(parents, buttons, passed):
    steps = []
    for i, button in enumerate(buttons):
        frame, actions, tested, hints, focus = parents[_key(buttons[:i])]
        steps.extend(hints)
        chosen = actions.index({'button': button})
        pi = None
        if passed and len(actions) > 1:
            # Winner distillation, not MCTS visits; all siblings were really probed.
            pi = [.1 / len(actions)] * len(actions)
            pi[chosen] += .9
        steps.append(dict(frame=frame, actions=actions, tested=tested, chosen=chosen, focus=focus, pi=pi, visits=None))
    return steps


def collect(kernel, task, *, seed, width, depth, cap, verify_cap, verify_limit, deadline=math.inf, trace=None,
            focus_limit=0, keep_prefix=False):
    """One unlocked, multi-opening beam. Never infer a loss from a pruned or unfinished prefix."""
    if task['split'] != 'train':
        raise ValueError('only train tasks may be collected')
    if any(type(x) is not int or x <= 0 for x in (width, depth, cap, verify_cap, verify_limit)):
        raise ValueError('rollout budgets must be positive integers')
    start = perf_counter()
    rng = random.Random(seed)
    config, target = task['config'], task['target']
    budget = dict(width=width, depth=depth, cap=cap, verify_cap=verify_cap, verify_limit=verify_limit,
                  simulations=0, focus_limit=focus_limit)
    stats = dict(probes=0, verified=0, chances=0, submitted=0, replayed=0, resumed=0, kernel_seconds=0.,
                 retries=0, unfinished=0, reached=0, timed_out=False, pinned_probes=0, hints=0)
    parents, scales, checked, records = {}, {}, set(), []
    kernel.load(config)
    stats['load_seconds'] = perf_counter() - start

    def probe(buttons, limit, cold=False, focus=(), retry=False):
        t = perf_counter()
        frame = kernel.probe(buttons, cap=limit, focus=focus, detail=True, cold=cold)
        elapsed = perf_counter() - t
        counters = frame['stats']
        status = Counter(r['status'] for r in frame['rows'])
        phase = 'cold' if cold else 'retry' if retry else 'hot'
        stats['pinned_probes'] += bool(focus)
        if trace is not None:
            trace.append(dict(name=task['name'], phase=phase, cold=cold, cap=limit, length=len(buttons),
                              buttons_sha256=digest(buttons), parent_sha256=digest(buttons[:-1]) if buttons else None,
                              focus_sha256=digest(focus), status=status, elapsed=elapsed, **counters))
        stats['verified'] += int(cold)
        for name, value in dict(probes=1, kernel_seconds=counters.get('seconds', 0.),
                                **{k: counters.get(k, 0) for k in ('chances', 'submitted', 'resumed', 'replayed')}).items():
            stats[name] += value
            key = f'{phase}_{name}'
            stats[key] = stats.get(key, 0) + value
        if 'budget' in status:
            for key, value in [('budget_probes', 1), ('budget_seconds', counters.get('seconds', 0.)),
                               ('budget_empty', int(status.keys().isdisjoint({'menu', 'win'})))]:
                stats[key] = stats.get(key, 0) + value
        return frame

    def explore(buttons, focus=(), limit=cap):
        frame = probe(buttons, limit, focus=focus)
        statuses = {r['status'] for r in frame['rows']}
        if 'budget' in statuses and statuses.isdisjoint({'menu', 'win'}) and verify_cap > limit:
            frame = probe(buttons, min(verify_cap, 2 * limit), focus=focus, retry=True)
            stats['retries'] += 1
            if any(r['status'] in ('menu', 'win') for r in frame['rows']):
                stats['rescued'] = stats.get('rescued', 0) + 1
        return frame

    def witness(buttons, frame):
        focus = parents[_key(buttons[:-1])][-1] if buttons else []
        hints, limit = [], cap
        while len(focus) < focus_limit:
            rows = _menus(frame) or [r for r in frame['rows'] if r['status'] == 'budget']
            if not rows:
                break
            row = max(rows, key=lambda r: r['w'])
            pin = next((p for p in _pins(frame, row) if p not in focus), None)
            if pin is None:
                break
            hints.append(dict(frame=frame, actions=[{'focus': pin}], focus=focus, chosen=0, pi=None, visits=None))
            stats['hints'] += 1
            focus = focus + [pin]
            limit = max(cap, len(row['trail']) + 4)
            frame = probe(buttons, limit, focus=focus)
        return frame, hints, focus, limit

    def verify(buttons):
        key = _key(buttons)
        if key in checked or len(checked) >= verify_limit:
            return
        checked.add(key)
        frame = probe(buttons, verify_cap, cold=True)
        statuses = {r['status'] for r in frame['rows']}
        if 'menu' in statuses and 'win' not in statuses and statuses.isdisjoint(_UNRESOLVED):
            stats['unfinished'] += 1
            if not keep_prefix:
                return
            q = None
        else:
            q = price(frame, target, task.get('condition'), explain=False)
        cold = {k: frame[k] for k in ('points', 'rows', 'stats', 'windows')}
        passed = q is not None and q['status'] == 'pass' and not q['has_unknown']
        records.append(dict(name=task['name'], split='train', config=config, target=target,
                            condition=task.get('condition'), source='witness' if focus_limit else 'beam', seed=seed,
                            budget=budget,
                            buttons=buttons, price=q, cold=cold, stats=stats,
                            steps=_trajectory(parents, buttons, passed)))

    root = explore([])
    for view in root['views']:
        _observe(scales, view)
    if (not _menus(root) and not focus_limit) or any(row['status'] == 'win' for row in root['rows']):
        verify([])
    frontier = [_Prefix([], root, -1, 0, {})]
    fallback, dead = None, None
    for d in range(1, depth + 1):
        if not frontier or len(checked) >= verify_limit:
            break
        children = []
        for parent in frontier:
            if perf_counter() >= deadline:
                stats['timed_out'] = True
                break
            frame, hints, focus, limit = witness(parent.buttons, parent.frame)
            choices = _buttons(frame)
            if not choices:
                verify(parent.buttons)
                continue
            parent.frame = frame
            stats['reached'] = d
            actions = [{'button': b} for b in choices]
            tested, wins = [], []
            for index, button in enumerate(choices):
                buttons = parent.buttons + [button]
                frame = explore(buttons, focus, limit)
                statuses = Counter(r['status'] for r in frame['rows'])
                tested.append(dict(statuses=statuses, chances=frame['stats']['chances']))
                if 'win' in statuses:
                    wins.append(buttons)
                menus = _menus(frame)
                if not menus:
                    if 'win' not in statuses and (dead is None or statuses.keys().isdisjoint(_UNRESOLVED)):
                        dead = buttons
                    continue
                view = frame['views'][max(menus, key=lambda r: r['w'])['view']]
                _observe(scales, view)
                if all(frame['views'][r['view']]['av'] > target['av'] for r in menus):
                    fallback = buttons
                    continue
                opening = index if d == 1 else parent.opening
                waits = parent.waits + int(button['step']['command'] == 'Wait')
                children.append(_Prefix(buttons, frame, opening, waits, view))
            parents[_key(parent.buttons)] = parent.frame, actions, tested, hints, focus
            for buttons in wins:
                verify(buttons)
            if len(checked) >= verify_limit:
                break
        if stats['timed_out']:
            break
        for child in children:
            child.rank(scales, target['av'])
            child.score += rng.uniform(-.025, .025)
        frontier = _trim(children, width, rng)
        if frontier:
            fallback = frontier[0].buttons
        if any(labels(r)[1] is not None for r in records):
            break
    if not stats['timed_out']:
        if dead is not None:
            verify(dead)
        if fallback is not None and not records:
            verify(fallback)
    stats['seconds'] = perf_counter() - start
    return records, stats


class _InvalidView(ValueError):
    pass


def _project(frame):
    views = []
    unit_keys = ('name', 'is_enemy', 'hp', 'max_hp', 'energy', 'max_energy', 'toughness', 'max_toughness', 'phase')
    for view in frame['views']:
        v = {k: view[k] for k in ('anchor', 'av', 'bp', 'legal', 'confirmation')}
        v['units'] = [{k: u[k] for k in unit_keys} for u in view['units']]
        views.append(v)
    rows = [{k: v for k, v in row.items() if k != 'detail'} for row in frame['rows']]
    return dict(points=frame['points'], rows=rows, views=views, menus=frame['menus'])


def _identity(buttons, focus):
    # Interleaved paths can have identical requests; preserve the original action objects until commit.
    return tuple(map(id, buttons)), tuple(map(id, focus))


class _CheckedProbes:
    """Reject the entire task on the first invalid public state, including unselected siblings."""

    def __init__(self, kernel, *, effects=False):
        self.kernel = kernel
        self.cost = Counter()
        self.invalid = None
        self.effects = effects
        self.hot = {}
        self.cold = {}

    def load(self, config):
        self.kernel.load(config)

    def probe(self, buttons, **kwargs):
        frame = self.kernel.probe(buttons, **kwargs)
        self.cost['probes'] += 1
        self.cost['verified'] += kwargs['cold']
        self.cost['kernel_seconds'] += frame['stats'].get('seconds', 0.)
        for k in ('chances', 'submitted', 'replayed', 'resumed'):
            self.cost[k] += frame['stats'].get(k, 0)
        if any((u.get('max_hp') or 0) < 0 for v in frame['views'] for u in v.get('units', ())):
            self.invalid = dict(buttons=buttons, request=kwargs, frame=frame)
            raise _InvalidView('negative public max_hp')
        if self.effects:
            focus, cold = kwargs['focus'], kwargs['cold']
            storage = self.cold if cold else self.hot
            key = digest(buttons) if cold else _identity(buttons, focus)
            attempts = []
            if key in storage:
                b, p, _, attempts = storage[key]
                if cold or b is not buttons or p is not focus or kwargs['cap'] <= attempts[-1]['cap']:
                    raise ValueError('ambiguous direct probe or retry')
            attempts.append(dict(probe_i=self.cost['probes'], cap=kwargs['cap'], stats=frame['stats']))
            storage[key] = buttons, focus, frame, attempts
        return frame

    def sidecar(self, record, record_sha256):
        if not self.effects or self.invalid:
            raise ValueError('no valid effect capture')
        prefix, children, diagnostic = [], [], []
        for step_i, step in enumerate(record['steps']):
            focus = step['focus']
            if step['frame'] is not self.hot[_identity(prefix, focus)][2]:
                raise ValueError('wrong parent frame')
            for action_i, action in enumerate(step['actions']):
                visits = None if step['visits'] is None else step['visits'][action_i]
                tested = step['tested'][action_i] if 'tested' in step else None
                if not visits and tested is None and action_i != step['chosen']:
                    continue
                kind = next(iter(action))
                b = prefix + [action['button']] if kind == 'button' else prefix
                p = focus + [action['focus']] if kind == 'focus' else focus
                trial = self.cold[digest(b)] if kind == 'stop' else self.hot[_identity(b, p)]
                buttons, pins, frame, attempts = trial
                if b != buttons or (bool(pins) if kind == 'stop' else tuple(pins) != tuple(p)):
                    raise ValueError('mismatched direct trial')
                statuses = Counter(x['status'] for x in frame['rows'])
                common = dict(step_i=step_i, action_i=action_i, visits=visits, attempts=attempts)
                if kind == 'button':
                    if tested is not None and (statuses != tested['statuses'] or
                                               frame['stats']['chances'] != tested['chances']):
                        raise ValueError('sibling summary mismatch')
                    children.append(dict(common, prefix_sha256=digest(prefix), focus_sha256=digest(focus),
                                         button_sha256=digest(action['button']), tested=tested, child=_project(frame)))
                diagnostic.append(dict(common, kind=kind, statuses=statuses, buttons=len(_buttons(frame)),
                                       has_menu='menu' in statuses, depth_hit=len(b) >= record['budget']['depth']))
            chosen = step['actions'][step['chosen']]
            if 'button' in chosen:
                prefix.append(chosen['button'])
        if prefix != record['buttons']:
            raise ValueError('record trajectory mismatch')
        return dict(record_sha256=record_sha256, children=children, diagnostic=diagnostic)


def write_effects(directory, stem, sidecar):
    filename = f'effects/{stem}.effects.gz'  # Not a trajectory: iter_records must never pick this up.
    path = directory / filename
    path.parent.mkdir(exist_ok=True)
    payload = json.dumps(sidecar, ensure_ascii=False, separators=(',', ':'), allow_nan=False).encode()
    data = gzip.compress(payload, compresslevel=3, mtime=0)
    tmp = path.with_suffix('.partial')
    stream = tmp.open('xb')
    try:
        with stream:
            stream.write(data)
        os.link(tmp, path)
    finally:
        tmp.unlink()
    return dict(path=filename, sha256=sha256(data).hexdigest(), size=len(data), children=len(sidecar['children']))


class _PriorLog:
    """Read the very same predictions T1 consumed; never call the net again for a receipt."""

    def __init__(self, policy):
        self.policy = policy
        self.pending = {}
        self.priors = {}

    def encode(self, config, target, buttons, frame, actions, focus, **kwargs):
        sample = self.policy.encode(config, target, buttons, frame, actions, focus, **kwargs)
        self.pending[id(sample)] = actions
        return sample

    def predict_batch(self, batch):
        result = self.policy.predict_batch(batch)
        for sample, (weights, _, _) in zip(batch, result, strict=True):
            actions = self.pending.pop(id(sample))
            # Keep the actual action list alive until selection; prefix hashes alone can alias distinct nodes.
            self.priors[id(actions)] = actions, _normalize(weights)
        return result


def collect_tree(kernel, task, policy, model_sha256, **budget):
    from tree import solve

    if task['split'] != 'train' or not int(digest(task['config'])[:8], 16) % 10:
        raise ValueError('tree rollout requires a training gradient-bucket configuration')
    if (policy is None) != (model_sha256 is None):
        raise ValueError('model identity required for model search only')
    logged = _PriorLog(policy) if policy is not None else None
    report = solve(kernel, task['config'], task['target'], logged, condition=task.get('condition'),
                   train=True, **budget)
    stats = report['stats']
    for step, trace in zip(report['steps'], stats['trace'], strict=True):
        actions = step['actions']
        prior = logged.priors[id(actions)][1] if logged else [1 / len(actions)] * len(actions)
        if (prior[step['chosen']] != trace['prior'] or step['chosen'] != trace['chosen']
                or max(prior) != trace['max_prior']):
            raise ValueError('observed model prior does not match T1 trace')
        step['prior'] = prior
    best = report['axes'][0] if report['axes'] else None
    record = {k: report[k] for k in ('config', 'target', 'condition', 'budget', 'stats', 'steps', 'buttons',
                                     'price', 'cold')}
    record.update(name=task['name'], split='train', seed=budget['seed'], model_sha256=model_sha256,
                  source='model_puct' if logged else 'uniform_puct',
                  best=None if best is None else {k: best[k] for k in ('buttons', 'price')})
    return [record], stats


def _planned(tasks, path):
    allowed = {r['name']: r for r in tasks if int(digest(r['config'])[:8], 16) % 10}
    names = json.loads(path.read_bytes())['names']
    if not names or len(names) != len(set(names)) or any(n not in allowed for n in names):
        raise ValueError('unknown, duplicated or held-out training task in plan')
    return [allowed[n] for n in names]


def _load_policy(args):
    if args.model is None:
        return None
    with args.model.open('rb') as stream:
        if file_digest(stream, 'sha256').hexdigest() != args.model_sha256:
            raise ValueError('unexpected model SHA256')
    from net import Policy
    if args.device == 'cuda':
        import torch
        torch.cuda.set_per_process_memory_fraction(2048 * 2**20 / torch.cuda.get_device_properties(0).total_memory)
    return Policy.load(args.model, device=args.device)


def _emit(stream, data):
    print(json.dumps(data, ensure_ascii=False, allow_nan=False, separators=(',', ':')), file=stream, flush=True)


def _utc():
    return datetime.now(timezone.utc).isoformat()


def run(args):
    from roster import load_split

    start, utc = perf_counter(), _utc()
    if args.course:
        from roster import load_course
        tasks = load_course(args.course)
    else:
        tasks = load_split('train')
    if args.plan:
        tasks = _planned(tasks + (load_split('train') if args.course else []), args.plan)
    else:
        tasks = _order(tasks)
        if args.method == 'tree':
            tasks = [t for t in tasks if int(digest(t['config'])[:8], 16) % 10]
    selected = tasks[args.offset:args.offset + args.count]
    if not selected:
        raise ValueError('empty rollout slice')
    args.out.mkdir(parents=True, exist_ok=False)
    root = Path(__file__).resolve().parents[2]
    sources = [Path(__file__), Path(__file__).with_name('records.py'), Path(__file__).with_name('roster.py'),
               *(bridge.AXIS / f'{stem}.py' for stem in ('beam', 'search', 'engine', 'pricing')),
               root / 'target/release/examples/axis_search.exe', root / f'examples/axis100/{args.course or "train"}.json']
    if args.method == 'tree':
        sources += [Path(__file__).with_name(stem + '.py') for stem in ('tree', 'pins', 'net', 'encode')]
        sources.append(bridge.AXIS / 'focus.py')
    if args.plan:
        sources += [args.plan.resolve(), root / 'examples/axis100/train.json']
    sha = {p.relative_to(root).as_posix() if p.is_relative_to(root) else str(p): sha256(p.read_bytes()).hexdigest()
           for p in sources}
    policy = _load_policy(args)
    with (args.out / 'run.json').open('x', encoding='utf-8') as stream:
        _emit(stream, dict(start=utc, argv=sys.argv, sha256=sha, train_count=len(tasks),
                           selected=[t['name'] for t in selected], data='target/tbg-480'))
    totals, distinct, passed, choices = Counter(), set(), set(), set()
    deadline = start + args.seconds
    with ((args.out / 'events.jsonl').open('x', encoding='utf-8') as log,
          (args.out / 'probes.jsonl').open('x', encoding='utf-8') as probes, Kernel() as kernel):
        for i, task in enumerate(selected, start=args.offset):
            if perf_counter() >= deadline:
                break
            kwargs = dict(seed=args.seed + i, cap=args.cap, depth=args.depth,
                          verify_cap=args.verify_cap, focus_limit=args.focus_limit)
            trace = [] if i - args.offset < 8 else None
            checked = _CheckedProbes(kernel, effects=args.effects)
            started = perf_counter()
            try:
                if args.method == 'tree':
                    kwargs.update(simulations=args.simulations, top=3, batch_size=args.batch_size)
                    records, stats = collect_tree(checked, task, policy, args.model_sha256, **kwargs)
                else:
                    kwargs.update(width=1 + i % args.width, verify_limit=args.verify_limit)
                    records, stats = collect(checked, task, **kwargs, deadline=deadline, trace=trace,
                                             keep_prefix=args.effects)
            except _InvalidView as exc:
                raw = args.out / f'invalid-{i:06}.json'
                with raw.open('x', encoding='utf-8') as stream:
                    _emit(stream, dict(name=task['name'], config_sha256=digest(task['config']),
                                       reason=str(exc), **checked.invalid))
                records = []
                stats = dict(checked.cost, invalid_view=True, evidence=raw.name,
                             evidence_sha256=sha256(raw.read_bytes()).hexdigest(), seconds=perf_counter() - started)
            for row in trace or ():
                print(json.dumps(row, separators=(',', ':')), file=probes)
            probes.flush()
            totals['tasks'] += 1
            totals.update({k: v for k, v in stats.items() if type(v) in (int, float, bool) and k not in
                           (*kwargs, 'train', 'root_actions', 'mean_max_prior', 'max_batch')})
            totals['no_record'] += not records
            files = []
            for j, record in enumerate(records):
                filename = f'records/{i:06}-{j:03}.json.gz'
                file_hash = write_record(args.out / filename, record)
                key = record_key(record)
                p, av = labels(record)
                q = record['price']
                if p is not None:
                    distinct.add(key[:2])
                if av is not None:
                    passed.add(key[:2])
                steps = record['steps']
                k = 0
                for step in steps:
                    visits = step['visits']
                    tried = len(step['actions']) if visits is None else sum(n > 0 for n in visits)
                    if step['pi'] is not None and tried >= 2:
                        choices.add((key[0], digest(record['buttons'][:k]), digest(step['focus'])))
                        totals['policy_steps'] += 1
                        totals['policy_actions'] += tried
                    k += 'button' in step['actions'][step['chosen']]
                totals['records'] += 1
                totals['resolved'] += p is not None
                totals['passed'] += av is not None
                totals['unresolved'] += q is not None and p is None
                totals['incomplete'] += q is None
                totals['steps'] += len(steps)
                totals['p_steps'] += len(steps) if p is not None else 0
                totals['av_steps'] += len(steps) if av is not None else 0
                files.append(dict(path=filename, sha256=file_hash, key=key, length=len(record['buttons']),
                                  status=q['status'] if q else 'unfinished', low=q['low'] if q else None,
                                  high=q['high'] if q else None, has_unknown=q['has_unknown'] if q else None, av=av))
                if args.effects:
                    evidence = checked.sidecar(record, file_hash)
                    files[-1]['effects'] = write_effects(args.out, f'{i:06}-{j:03}', evidence)
            _emit(log, dict(index=i, name=task['name'], team=task['team'], budget=kwargs, stats=stats,
                            files=files, elapsed=perf_counter() - start))
    elapsed = perf_counter() - start
    summary = dict(start=utc, end=_utc(), elapsed=elapsed, totals=totals, next_offset=args.offset + totals['tasks'],
                   distinct_resolved=len(distinct), distinct_passed=len(passed), distinct_policy_menus=len(choices),
                   resolved_per_s=len(distinct) / elapsed, passed_per_s=len(passed) / elapsed,
                   menus_per_s=len(choices) / elapsed)
    with (args.out / 'summary.json').open('x', encoding='utf-8') as stream:
        _emit(stream, summary)
    _emit(sys.stdout, summary)


def main(argv=None):
    cli = argparse.ArgumentParser(description=__doc__)
    cli.add_argument('--out', type=Path, required=True, help='new directory; existing runs are immutable')
    cli.add_argument('--course', choices=['c1'], help='independent, hash-pinned train course')
    cli.add_argument('--plan', type=Path, help='ordered training names, checked against gradient-bucket whitelist')
    cli.add_argument('--method', choices=['beam', 'tree'], default='beam')
    cli.add_argument('--effects', action='store_true', help='retain actual direct button outcomes outside model inputs')
    cli.add_argument('--model', type=Path, help='axis100 checkpoint; tree without a checkpoint uses uniform priors')
    cli.add_argument('--model-sha256')
    cli.add_argument('--device', choices=['cpu', 'cuda'], default='cpu')
    cli.add_argument('--simulations', type=int, default=4)
    cli.add_argument('--batch-size', type=int, default=4)
    for key, default in dict(seed=480, offset=0, count=512, seconds=120, width=2, cap=8, focus_limit=0,
                             depth=32, verify_cap=128, verify_limit=4).items():
        cli.add_argument('--' + key.replace('_', '-'), type=int, default=default)
    args = cli.parse_args(argv)
    if ((args.model is None) != (args.model_sha256 is None)
            or (args.model is not None and args.method != 'tree') or (args.device == 'cuda' and not args.model)):
        cli.error('a model requires --method tree and --model-sha256; CUDA requires a model')
    for name, value in vars(args).items():
        if type(value) is int and value < (0 if name in ('offset', 'seed', 'focus_limit') else 1):
            cli.error(f'invalid {name}')
    run(args)


if __name__ == '__main__':
    main()
