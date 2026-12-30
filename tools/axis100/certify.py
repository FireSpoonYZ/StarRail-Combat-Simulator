"""从空串搜索；若尚未达标，最多另选一条原串从头冷验 8192 次分裂。"""

import argparse
from fractions import Fraction
import sys
from time import perf_counter

import axis100
import axis
from bench import Meter
from evaluate import _write
from pricing import _compile, _histories, _holds, price
from records import digest


CERTIFY_CAP = 8192


def _support(frame, target, condition):
    """Count only budget mass not already ruled out by the user's hard condition."""
    expr = _compile(condition) if condition is not None else None
    low = possible = Fraction(0)
    leaves = 0
    for row, history, mass in _histories(frame):
        status = row['status']
        if status == 'off_focus':
            raise RuntimeError('无锁冷验出现 off_focus')
        if status == 'budget':
            leaves += 1
            if expr is None or _holds(expr, history, row['at']) is not False:
                possible += mass
        elif (status == 'win' and row['av'] <= target['av'] and sum(row['turns']) <= target['cycles']
              and (expr is None or _holds(expr, history, None))):
            low += mass
    return low, possible, leaves


def select(cold, report):
    target, condition = report['target'], report['condition']
    if any(a['price']['status'] == 'pass' for a in report['axes']):
        return 'already_passed', None
    alpha = Fraction(str(target['alpha']))
    best = chosen = None
    for probe in cold:
        low, budget, leaves = _support(probe['frame'], target, condition)
        if low >= alpha:
            raise RuntimeError('原榜遗漏已过线候选')
        if not 0 < low < alpha <= low + budget:
            continue
        order = -low, leaves, probe['probes']
        if best is None or order < best:
            best, chosen = order, probe
    return ('selected', chosen) if chosen else ('no_eligible' if report['axes'] else 'no_axis', None)


def _save(folder, report):
    for item in report['axes']:
        axis.check_buttons(item['buttons'])
    stats = report['stats']
    text = axis100.markdown(report)
    if stats.get('method') == 'guided':
        text = text.replace(f"PUCT 搜索：每根模拟 {stats['simulations']} 次",
                            f"模型引导的分支搜索：每层宽度 {stats['simulations']}")
    folder.mkdir(parents=True)
    _write(folder / 'report.json', report)
    with (folder / 'report.md').open('x', encoding='utf-8', newline='\n') as f:
        f.write(text)
    print(folder / 'report.md')


def _certify(kernel, base, chosen, folder):
    target, condition = base['target'], base['condition']
    buttons = axis.check_buttons(chosen['buttons'])
    frame = chosen['frame']
    q = price(frame, target, condition)
    if q['status'] != 'unknown':
        raise RuntimeError('补验只允许尚未判定的原串')
    src = folder / 'selection.json'
    _write(src, dict(config=base['config'], target=target, condition=condition,
                     axes=[dict(buttons=buttons, windows=frame['windows'], price=q)],
                     stats=dict(cap=chosen['cap'], probe=chosen['probes'], seconds=chosen['seconds'])))
    args = argparse.Namespace(input=src, axis=None, config=None, alpha=None, av=None, cycles=None,
                              condition=None, cap=CERTIFY_CAP)
    meter = Meter(kernel)
    result = axis.verify(args, meter)
    elapsed = meter.finish()
    item, = result['axes']
    new = item['price']
    if (any(result[k] != base[k] for k in ('config', 'target', 'condition')) or item['buttons'] != buttons
            or any(r['status'] == 'off_focus' for r in meter.cold[0]['frame']['rows'])
            or new['low'] < q['low'] or new['high'] > q['high']):
        raise RuntimeError('高额冷验与原输入或原概率界不一致')
    stats = base['stats']
    if not stats['simulations']:
        item['prediction'] = stats['root_prediction']
    result['stats'].update(seconds=elapsed, model=stats['model'], model_sha256=stats['model_sha256'],
                           source_sha256=axis100.sha(src), **meter.cost)
    _save(folder / 'supplement', result)
    return new['status']


def run(args):
    if args.out.exists():
        raise FileExistsError(f'拒绝覆盖已有路径：{args.out}')
    if args.verify_cap >= CERTIFY_CAP:
        raise ValueError(f'初验 --verify-cap 须小于补验上限 {CERTIFY_CAP}')
    kwargs = axis100.options(args)
    target, condition = axis.requirements(args, None)
    config = axis.read_json(args.config)
    if not isinstance(config, dict) or args.cycles >= 2 ** 64:
        raise ValueError('需要 BattleInput 对象与有效原生耗轮上限')
    axis100.setup(args.data)
    policy = axis100.load_policy(args.model, args.device)
    if args.guided:
        from guided import solve
    else:
        from tree import solve
    with axis100.Kernel(exe=args.exe, data=args.data) as raw:
        kernel = axis100.CheckedKernel(raw)
        meter = Meter(kernel)
        base = solve(meter, config, target, policy, condition=condition, **kwargs)
        elapsed = meter.finish()
        stats = base['stats']
        if (base['config'], base['target'], base['condition']) != (config, target, condition):
            raise RuntimeError('搜索结果更改了原配置、目标或条件')
        if not args.simulations and (len(meter.cold) > 1 or any(
                digest(p['buttons']) != stats['selected_buttons_sha256'] for p in meter.cold)):
            raise RuntimeError('裸网只能补验实走的同一串')
        stats.update(model=str(args.model), model_sha256=axis100.sha(args.model), size=policy.size,
                     n_params=policy.n_params, steps=policy.steps, device=policy.device)
        _save(args.out, base)
        start = perf_counter()
        reason, chosen = select(meter.cold, base)
        _write(args.out / 'decision.json', dict(reason=reason, cap=CERTIFY_CAP, search_seconds=elapsed,
               selection_seconds=perf_counter() - start, cold_probes=len(meter.cold),
               selected_probe=chosen['probes'] if chosen else None, report_sha256=axis100.sha(args.out / 'report.json')))
        if chosen:
            print('补验结果：', _certify(kernel, base, chosen, args.out))
        else:
            print('未补验：', dict(already_passed='已有达标轴', no_axis='没有成品',
                                no_eligible='没有满足补验条件的候选')[reason])


def main(argv=None):
    argv = sys.argv[1:] if argv is None else argv
    if argv and argv[0] in ('probe', 'verify'):
        return axis.main(argv)
    cli = axis100.parser()
    cli.description = __doc__
    cli.add_argument('--guided', action='store_true', help='置于 search 前；用模型引导的分支搜索，模拟数作为层宽')
    args = cli.parse_args(argv)
    if args.command != 'search':
        cli.error('--guided 仅用于 search')
    try:
        run(args)
    except (OSError, ValueError, RuntimeError, ArithmeticError, ImportError) as exc:
        cli.error(str(exc))


if __name__ == '__main__':
    main()
