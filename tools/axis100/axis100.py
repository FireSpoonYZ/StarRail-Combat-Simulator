"""4.8.0 固定轴：从空串用 axis100 权重搜索，输出可由 v0 独立复核的报告。"""

import argparse
from hashlib import file_digest
import json
import os
from pathlib import Path
import sys

import bridge
import axis
from display import render
from engine import Kernel, _EXE


ROOT = bridge.AXIS.parents[1]


def sha(path):
    with Path(path).open('rb') as f:
        return file_digest(f, 'sha256').hexdigest()


def setup(data):
    for key in ('OMP_NUM_THREADS', 'MKL_NUM_THREADS', 'OPENBLAS_NUM_THREADS'):
        os.environ[key] = '1'
    os.environ['HSR_AXIS_DATA'] = str(data.resolve())


def budgets(parser):
    parser.add_argument('--device', choices=['cpu', 'cuda'], default='cpu')
    parser.add_argument('--simulations', type=axis.natural, default=4, help='每根模拟数；0 为纯模型单走，不补招')
    parser.add_argument('--batch-size', type=axis.natural, default=8, help='批推理上限')
    parser.add_argument('--depth', type=axis.natural, default=32, help='最多按键数，含等待与确认')
    parser.add_argument('--cap', type=axis.natural, default=12, help='每次热探初始分裂上限')
    parser.add_argument('--verify-cap', type=axis.natural, default=128, help='每个成品撤销探索锁后的冷验分裂上限')
    parser.add_argument('--top', type=axis.natural, default=3, help='至多保留几条冷验候选')
    parser.add_argument('--focus-limit', type=axis.natural, default=2, help='主动随机提案上限，0 关闭')
    parser.add_argument('--seed', type=axis.natural, default=480, help='搜索探索种子，不指定战斗随机结果')
    parser.add_argument('--exe', type=Path, default=_EXE)
    parser.add_argument('--data', type=Path, default=ROOT / 'target/tbg-480')
    parser.add_argument('--out', type=Path, required=True, help='新目录，拒绝覆盖')


def options(args):
    if not args.top or not args.batch_size:
        raise ValueError('--top 和 --batch-size 必须为正整数')
    return {k: getattr(args, k) for k in ('simulations', 'batch_size', 'depth', 'cap', 'verify_cap',
                                         'top', 'focus_limit', 'seed')}


def parser():
    cli = argparse.ArgumentParser(description=__doc__)
    commands = cli.add_subparsers(dest='command', required=True)
    search = commands.add_parser('search', help='加载 .pt 模型，从入场前搜索固定轴',
                                 formatter_class=argparse.ArgumentDefaultsHelpFormatter)
    search.add_argument('config', type=Path, help='BattleInput JSON')
    search.add_argument('--model', type=Path, required=True, help='可信本地 axis100 .pt 权重')
    search.add_argument('--alpha', type=axis.target_number, default=.8, help='联合成功概率下限 (0,1]')
    search.add_argument('--av', type=axis.target_number, default=180., help='总 AV 上限')
    search.add_argument('--cycles', type=axis.natural, default=0, help='原生总耗轮上限')
    search.add_argument('--condition', type=Path, help='可选硬条件 JSON，支持 must/if/and/or/not')
    budgets(search)
    for name, help_text in [('verify', '独立撤锁复核报告（v0）'), ('probe', '检查动态事件与菜单（v0）')]:
        commands.add_parser(name, help=help_text)
    return cli


def load_policy(path, device):
    if path.suffix.lower() != '.pt' or not path.is_file():
        raise ValueError(f'--model 需要本地 axis100 .pt 权重：{path}')
    from net import Policy
    if device == 'cuda':
        import torch
        total = torch.cuda.get_device_properties(0).total_memory
        torch.cuda.set_per_process_memory_fraction(min(1., 2048 * 2**20 / total))
    return Policy.load(path, device=device)


class CheckedKernel:
    """Reject the first invalid public observation, including cold and non-model probes."""

    def __init__(self, kernel):
        self.kernel = kernel
        self.load = kernel.load
        self.invalid = None

    def probe(self, buttons, *, cap=128, focus=(), detail=True, cold=False):
        from encode import InvalidView, invalid_view
        frame = self.kernel.probe(buttons, cap=cap, focus=focus, detail=detail, cold=cold)
        if invalid_view(frame):
            self.invalid = dict(buttons=buttons, cap=cap, focus=list(focus), detail=detail, cold=cold, frame=frame)
            raise InvalidView('invalid_view: 公开帧出现负的 max_hp，不作正常局面计价')
        return frame


def markdown(report):
    text = render(report)
    if report['condition'] is not None:
        # The v0 renderer describes its own network, which had no hard-condition input.
        text = text.replace('；v0 裸网不编码该条件，不能据此改键。', '；模型可见硬条件。')
        text = text.replace('裸网预测（非验收）：未编码硬条件，不能视为联合达标率；', '裸网预测（非验收）：')
    return text


def run(args):
    if args.out.exists():
        raise FileExistsError(f'拒绝覆盖已有路径：{args.out}')
    kwargs = options(args)
    target, condition = axis.requirements(args, None)
    config = axis.read_json(args.config)
    if not isinstance(config, dict) or args.cycles >= 2 ** 64:
        raise ValueError('需要 BattleInput 对象与有效原生耗轮上限')
    setup(args.data)
    policy = load_policy(args.model, args.device)
    from tree import solve
    with Kernel(exe=args.exe, data=args.data) as kernel:
        report = solve(CheckedKernel(kernel), config, target, policy, condition=condition, **kwargs)
    if (report['config'], report['target'], report['condition']) != (config, target, condition):
        raise RuntimeError('搜索结果更改了原配置、目标或条件')
    for item in report['axes']:
        axis.check_buttons(item['buttons'])
    report['stats'].update(model=str(args.model), model_sha256=sha(args.model), size=policy.size,
                           n_params=policy.n_params, steps=policy.steps, device=policy.device)
    payload = json.dumps(report, ensure_ascii=False, allow_nan=False, indent=2) + '\n'
    text = markdown(report)
    args.out.mkdir(parents=True)
    for suffix, content in [('json', payload), ('md', text)]:
        path = args.out / f'report.{suffix}'
        with path.open('x', encoding='utf-8', newline='\n') as f:
            f.write(content)
        print(path)
    count = sum(item['price']['status'] == 'pass' for item in report['axes'])
    print(f'冷验达标 {count}/{len(report["axes"])} 条留存候选；未产出不代表无解。')


def main(argv=None):
    argv = sys.argv[1:] if argv is None else argv
    if argv and argv[0] in ('verify', 'probe'):
        return axis.main(argv)
    cli = parser()
    args = cli.parse_args(argv)
    try:
        run(args)
    except (OSError, ValueError, RuntimeError, ArithmeticError, ImportError) as exc:
        cli.error(str(exc))


if __name__ == '__main__':
    main()
