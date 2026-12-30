"""只读 Axis100 报告生成中文实战操作手册，不调用模型或模拟器。"""

import argparse
import json
from pathlib import Path
from shlex import quote

from axis100 import axis, sha
from display import _bounds, _code, _KINDS, _pct, _RESULTS, _unit, _WINDOWS
from records import digest


_EVENTS = {'Crit': '暴击', 'ByRandomChance': '概率判定', 'ModifierChance': '状态命中判定',
           'RandomConfig': '随机配置', 'Retarget': '重新选靶', 'Bounce': '弹射落点',
           'TargetShuffle': '目标洗牌', 'EnemyTarget': '敌方选靶',
           'SetDynamicValueByRandom': '随机赋值', 'RandomSelectInTargetList': '从目标列表抽取'}


def _event(event, unit):
    d = event['id']
    when = f"第 {event['after']} 键后" if event['after'] else '首键前'
    target = ' → ' + unit(d['target']) if d.get('target') else ''
    kind = _EVENTS.get(d['kind'], '随机事件')
    detail = json.dumps(d, ensure_ascii=False, separators=(',', ':'))
    return f"{when}，{unit(d['actor'])}{target}，{kind}（抽取序号 {d['occurrence']}） {_code(detail)}"


def _value(event, value, unit):
    if value is None:
        return '未发生'
    if event['id']['kind'] == 'Crit' and value in ('true', 'false'):
        return ('暴击' if value == 'true' else '未暴击') + ' ' + _code(value)
    if value.startswith('UID_'):
        return unit(value)
    return _code(json.dumps(value, ensure_ascii=False))


def _condition(rule, unit):
    op, arg = next(iter(rule.items()))
    if op == 'not':
        return f'非（{_condition(arg, unit)}）'
    if op in ('and', 'or'):
        return '（' + (' 且 ' if op == 'and' else ' 或 ').join(_condition(c, unit) for c in arg) + '）'
    test = '必须出现且取值为' if op == 'must' else '若出现则取值为（未出现也满足）'
    return _event(arg, unit) + '：' + test + '、'.join(_value(arg, v, unit) for v in arg['values'])


def _certificate(q, unit):
    proof = q.get('explanation')
    if q['has_unknown'] or not proof:
        return ['没有完整等价条件证书；不能推断某次随机结果必需。']
    clauses = proof['any_of']
    if not clauses:
        return ['在本次完整枚举的范围内，没有满足全部要求的历史。']
    if [] in clauses:
        return ['在本次完整枚举的范围内，所有历史均已证满足全部要求。']
    events = proof['events']
    lines = ['在本次完整枚举范围内，仅部分历史满足要求。下列任一组成立即可，同组各项须同时成立：', '']
    for i, event in enumerate(events, 1):
        lines.append(f'- E{i}：{_event(event, unit)}')
    for clause in clauses:
        lines.append('- **条件组**：' + ' 且 '.join(f'E{i + 1} = {_value(events[i], v, unit)}' for i, v in clause))
    return lines


def _trace(stats):
    if 'trace' not in stats or 'selected_buttons_sha256' not in stats:
        return None, []
    buttons, pins = [], []
    for i, step in enumerate(stats['trace'], 1):
        if step['buttons_sha256'] != digest(buttons):
            raise ValueError('实走轨迹前缀摘要不符')
        action = step['action']
        if action.keys() == {'button'}:
            buttons.append(action['button'])
        elif action.keys() == {'focus'}:
            pins.append(action['focus'])
        elif action != {'stop': True}:
            raise ValueError('无法识别实走动作')
        elif i != len(stats['trace']):
            raise ValueError('实走 STOP 必须是最后一次决策')
    key = digest(axis.check_buttons(buttons))
    if key != stats['selected_buttons_sha256'] or (stats.get('selected') and stats['selected']['buttons_sha256'] != key):
        raise ValueError('实走轨迹与整串摘要不符')
    return buttons, pins


def _source(report, original):
    if original is None:
        return report['stats']
    base = axis.read_json(original)
    selection = original.with_name('selection.json')
    if sha(selection) != report['stats'].get('source_sha256'):
        raise ValueError('补验来源与 selection.json 摘要不符')
    selected = axis.read_json(selection)
    if (any(report[k] != base[k] or report[k] != selected[k] for k in ('config', 'target', 'condition'))
            or base['stats']['model_sha256'] != report['stats']['model_sha256']
            or axis.selected(report, None) != axis.selected(selected, None)):
        raise ValueError('补验与原报告的配置、目标、条件、模型或完整按钮不符')
    decision = original.with_name('decision.json')
    if decision.is_file():
        proof = axis.read_json(decision)
        if (proof['reason'] != 'selected' or proof['selected_probe'] != selected['stats']['probe']
                or proof['cap'] != report['stats']['cap'] or proof['report_sha256'] != sha(original)):
            raise ValueError('decision.json 未绑定此原报告和补验选择')
    else:
        # 早期离线重放包只保留两份摘要；没有来源绑定就不能判断实走归属。
        receipt = original.with_name('receipt.json')
        if not receipt.is_file():
            return {}
        hashes = axis.read_json(receipt)['output_sha']
        if hashes['report.json'] != sha(original) or hashes['selection.json'] != sha(selection):
            raise ValueError('receipt.json 未绑定此原报告和补验选择')
    return base['stats']


def _keys(item, unit):
    buttons = axis.check_buttons(item['buttons'])
    if not buttons:
        return ['空串（0 键）。']
    lines = ['| 键 | 已观测总 AV | 波/回合 · 窗口拥有者 · 行动/序号 | 实际输入与施放者 | 目标组（原顺序） |',
             '|---:|---:|---|---|---|']
    for i, (button, window) in enumerate(zip(buttons, item['windows'], strict=True), 1):
        step = button['step']
        a, cmd = step['anchor'], step['command']
        when = '未观测，不保证可执行'
        if window is not None:
            lo, hi = window['min_av'], window['max_av']
            when = str(lo) if lo == hi else f'{lo}–{hi}'
        kind = _WINDOWS.get(a['window']) or _code(a['window'])
        where = (f"W{a['wave']}/T{a['turn']} · {kind} · {unit(a['actor'])} "
                 f"(出生 {a['spawn']}) · a{a['action']}/#{a['occurrence']}")
        if a['source'] != 'Turn':
            source, detail = next(iter(a['source'].items()))
            if source == 'Insert':
                where += f" · 插入序号 {detail['ordinal']}"
            else:
                where += f" · 连续步 {detail['step']}"
                if source == 'Confirm':
                    where += f" · 确认序号 {detail['press']}"
        if cmd == 'Wait':
            action, targets = '等待（Wait，不施放）', '—'
        else:
            confirm = cmd == 'Confirm'
            cast = (button['binding'] if confirm else cmd)['Cast']
            skill = _KINDS.get(cast['kind']) or _code(cast['kind'])
            action = f"{unit(cast['actor'])} · {skill} {_code(cast['skill_key'])}"
            if confirm:
                action = '确认（Confirm，绑定原技能）' + action
            targets = ' → '.join(unit(t) for t in cast['targets']) or '无指定目标'
        lines.append(f'| {i} | {when} | {where} | {action} | {targets} |')
    return lines


def _check_price(q, target):
    status, av, low, high = q['status'], q['av'], q['low'], q['high']
    alpha = target['alpha']
    # Rounded probability bounds can equal alpha on either side of the exact threshold.
    if (status not in _RESULTS or not 0 <= low <= high <= 1
            or (status == 'pass' and low < alpha) or (status == 'fail' and high > alpha)
            or (status == 'unknown' and not (q['has_unknown'] and low <= alpha <= high))
            or (status == 'pass') != (av is not None)
            or (av is not None and (type(av) not in (int, float) or not 0 <= av <= target['av']
                                    or not any(t['av'] == av for t in q['times'])))
            or any(sum(t['turns']) > target['cycles'] for t in q['times'])):
        raise ValueError('原价与目标、达标状态或时钟矛盾；请用 verify 重新计价')


def render(report, path, *, original=None):
    args = argparse.Namespace(alpha=None, av=None, cycles=None, condition=None)
    target, condition = axis.requirements(args, report)
    config, axes = report['config'], report['axes']
    stats = _source(report, original)
    actual, pins = _trace(stats)
    slots = config.get('avatars', [])
    positions = {f"UID_{a['id']}": i for i, a in enumerate(slots, 1)}

    def unit(name):
        return (f'槽 {positions[name]} ' if name in positions else '') + _unit(name)

    def slot(i):
        if type(i) is not int or not 0 <= i < len(slots):
            raise ValueError('preBattle 站位索引越界')
        return unit(f"UID_{slots[i]['id']}")

    mode = config.get('endgame') or {}
    passed = sum(a['price']['status'] == 'pass' for a in axes)
    lines = ['# 实战操作手册 · 固定轴', '',
             f"> 只展示 {_code(Path(path).as_posix())} 的原价，未重新验价，也未验证原价签名。"
             '若改过配置、按键、目标或硬条件，旧价不能沿用。有候选时请按文末命令复验。', '',
             f"**{passed}/{len(axes)} 条候选已达标**。要求：联合成功率 ≥ {_pct(target['alpha'])}，"
             f"总 AV ≤ {target['av']}，原生总耗轮 ≤ {target['cycles']}。", '',
             f"- 关卡 {_code(config.get('stageId', '未指定'))} · 模式 {_code(mode.get('mode', '未指定'))}"
             + ''.join(f' · {k}={_code(mode[k])}' for k in ('groupId', 'tierce') if k in mode),
             f"- 开局战技点（initialBP）：{_code(config.get('initialBP', '未指定'))}。站位从 1 数，JSON 索引从 0 数。"]
    for i, a in enumerate(slots):
        energy = _pct(a['initialEnergyRatio']) if a.get('initialEnergyRatio') is not None else '未指定'
        lines.append(f'- {slot(i)}（avatars[{i}]）：初能比例 {energy}。')
    opening = config.get('preBattle')
    if opening:
        order = ' → '.join(slot(i) for i in opening['techniqueOrder']) or '无'
        lines.append(f"- 秘技顺序：{order}；主动攻击：{slot(opening['attackerSlot'])}。")
    else:
        lines.append('- 未指定 preBattle，不补秘技或入场攻击。')
    lines.extend(['- 以上是开局配置，不是特殊能量池或入场回调结算后的实际读数。',
                  '- 用户硬条件：' + (_condition(condition, unit) if condition else '无（按自然概率）。'), '',
                  '每条轴独立执行，不能看抽取结果换轴或改招。窗口拥有者不一定是施放者。'
                  '每行按一次，等待与确认也各占一键；确认沿用绑定，整组目标不能重排或拆选。'
                  '时钟是成功提交的观测范围，不是可任意挪键的时间段。', ''])
    if not axes:
        lines.append('本次预算内未生成可复核的候选，不代表无解。')
    for i, item in enumerate(axes, 1):
        q, buttons = item['price'], item['buttons']
        _check_price(q, target)
        role = '实走归属未知' if actual is None else '实走整串' if actual == buttons else '其他搜索串（兄弟）'
        pending = q['unknown_by_status']
        if pending['off_focus']:
            raise ValueError('冷验仍有探索锁外质量，不能展示为无锁结果')
        lines.extend([f"## 轴 {i} · {_RESULTS[q['status']]} · {role} · {len(buttons)} 键", '',
                      f"**联合成功率：{_bounds(q['low'], q['high'])}**。预算截断 {_pct(pending['budget'])}，"
                      f"机制未知 {_pct(pending['unknown'])}。"])
        if q['has_unknown']:
            lines.append('仍有未决历史（极小质量可能显示为零），不保证全部世界可执行。未决不是失败。')
        if q['av'] is not None:
            qualifier = '（仍有未决，只是已证上界）' if q['has_unknown'] else ''
            lines.append(f"同串最早已证达标总 AV：**{q['av']}**{qualifier}。")
        if q['status'] == 'fail':
            lines.append('只否定这一条整串，不代表其他操作也失败。')
        if condition:
            diagnostic = '不可确定或分母为零' if q['conditional'] is None else _pct(q['conditional'])
            lines.append(f"无硬条件成功界 {_bounds(*q['natural'])}；条件成立界 {_bounds(*q['evidence'])}；"
                         f'条件成功率 {diagnostic}（仅诊断，不作判定）。')
        lines.extend(['', *_keys(item, unit), '', *_certificate(q, unit), ''])
        if actual == buttons and pins:
            for pin in pins:
                lines.append(f"- 轴 {i} 实走探索提案（不作必需条件）：{_event(pin, unit)} → {_value(pin, pin['value'], unit)}")
            lines.append('')
    lines.extend(['## 复验边界', '', '以原生胜利、全员生还、完整输入、时钟、耗轮及硬条件的联合质量验收；'
                  '分母是入场前的全部历史。百分比可能舍入，以原报告的 `price.status` 为准。'
                  '实走的临时随机提案不是用户硬条件，冷验全部撤销，也不能据此推断必要条件。'])
    if axes:
        cap = report['stats'].get('verify_cap', report['stats'].get('cap'))
        if type(cap) is not int or cap < 0:
            raise ValueError('缺少有效的冷验分裂上限')
        lines.extend(['', '完整锚、来源、绑定和原价以输入 JSON 为准。以下命令在仓库根运行，输出目录须不存在。'
                      '使用外置内核或数据时，须追加同版 `--exe` 和 `--data` 路径。'
                      'v0 重新计价，不自动比较原报告，也不经过 Axis100 的负 max_hp 拦截。', '', '```sh',
                      f'python tools/axis/axis.py verify {quote(Path(path).as_posix())} --cap {cap} --out target/player-recheck', '```'])
    return '\n'.join(lines) + '\n'


def main(argv=None):
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('report', type=Path, help='搜索或补验的 report.json')
    parser.add_argument('--config', type=Path, help='可选原始 BattleInput，须与报告内配置完全一致')
    parser.add_argument('--original', type=Path, help='补验的原搜索报告；同目录需有 selection.json')
    parser.add_argument('--out', required=True, type=Path, help='新建 Markdown 文件，拒绝覆盖')
    args = parser.parse_args(argv)
    try:
        report = axis.read_json(args.report)
        if args.config and digest(axis.read_json(args.config)) != digest(report['config']):
            raise ValueError('原配置与报告内配置不符，不可换队沿用旧价')
        text = render(report, args.report, original=args.original)
        with args.out.open('x', encoding='utf-8', newline='\n') as f:
            f.write(text)
    except (OSError, ValueError, KeyError, TypeError, IndexError, AttributeError, ArithmeticError) as exc:
        parser.error(str(exc))


if __name__ == '__main__':
    main()
