"""Render the cold-verified fixed strings, never an exploration branch or an inferred tactic."""

from decimal import Decimal
import json


_NAMES = {
    1003: '姬子', 1005: '卡芙卡', 1006: '银狼', 1013: '黑塔', 1101: '布洛妮娅', 1103: '希露瓦',
    1106: '佩拉', 1108: '桑博', 1109: '虎克', 1111: '卢卡', 1112: '托帕&账账', 1202: '停云',
    1204: '景元', 1210: '桂乃芬', 1212: '镜流', 1217: '藿藿', 1218: '椒丘', 1220: '飞霄',
    1222: '灵砂', 1223: '貊泽', 1224: '三月七·巡猎', 1225: '忘归人', 1301: '加拉赫', 1302: '银枝',
    1303: '阮·梅', 1304: '砂金', 1306: '花火', 1309: '知更鸟', 1310: '流萤', 1313: '星期日',
    1314: '翡翠', 1317: '乱破', 1321: '大丽花', 1401: '大黑塔', 1403: '缇宝', 1405: '那刻夏',
    1501: '火花', 1502: '爻光', 1503: '真珠', 1506: '银狼 LV.999', 1511: '虚照', 8005: '开拓者·同谐',
}
_KINDS = {'Basic': '普攻', 'Skill': '战技', 'Ultimate': '终结技', 'Technique': '秘技',
          'Talent': '天赋', 'FollowUp': '追加攻击', 'MemospriteSkill': '忆灵技', 'ElationSkill': '欢愉技'}
_WINDOWS = {'Opening': '开场', 'BeforeAction': '行动前', 'BetweenEnemyActions': '敌方行动间',
            'Primary': '主行动', 'Insert': '插入', 'Continuous': '连续行动', 'Confirm': '确认',
            'AfterAction': '行动后', 'AfterTurn': '回合后'}
_RESULTS = {'pass': '已达标', 'unknown': '未决', 'fail': '未达标'}


def _code(value):
    text = str(value).replace('`', r'\u0060').replace('|', r'\|').replace('\r', r'\r').replace('\n', r'\n')
    return f'`{text}`'


def _unit(name):
    uid = str(name).removeprefix('UID_')
    label = _NAMES.get(int(uid)) if uid.isdecimal() else None
    return f'{label} {_code(name)}' if label else _code(name)


def _pct(p):
    return f'{(Decimal(str(p)) * 100).normalize():f}%'


def _bounds(lo, hi):
    return _pct(lo) if lo == hi else f'[{_pct(lo)}, {_pct(hi)}]'


def _event(event):
    d = event['id']
    when = f"第 {event['after']} 键后" if event['after'] else '首键前'
    target = f" → {_unit(d['target'])}" if d.get('target') else ''
    coords = ', '.join(f'{key}={d[key]}' for key in ('wave', 'turn', 'attack', 'spawn', 'target_spawn', 'occurrence')
                       if key in d)
    path = _code(d['path']) if 'path' in d else ''
    return f"{when}，{_unit(d.get('actor', '—'))}{target} 的 {_code(d['kind'])} {_code(d.get('ability', ''))} {path}（{coords}）"


def _condition(condition):
    op, arg = next(iter(condition.items()))
    if op == 'not':
        return f'非（{_condition(arg)}）'
    if op in ('and', 'or'):
        joiner = ' 且 ' if op == 'and' else ' 或 '
        return '（' + joiner.join(map(_condition, arg)) + '）'
    values = '、'.join(_code(json.dumps(v, ensure_ascii=False)) for v in arg['values'])
    rule = '必须出现且取值为' if op == 'must' else '若出现则取值为'
    return f'（{_event(arg)}：{rule} {values}）'


def _certificate(price):
    cert = price.get('explanation')
    if not cert or price.get('has_unknown', price['unknown']) or price['status'] == 'unknown':
        return ['无完整等价条件证书；不能把探索中选定的随机结果当成必要条件。']
    alternatives = cert['any_of']
    if not alternatives:
        return ['在本次枚举支持上，联合成功条件恒假。']
    if [] in alternatives:
        return ['在本次枚举支持上，联合成功条件恒真。']
    lines = ['**联合成功的等价条件**（仅限本次枚举支持；不是临场改招指令）', '']
    for i, event in enumerate(cert['events'], 1):
        lines.append(f'- E{i}：{_event(event)}')
    lines.extend(['', '满足下列任一组即可；同组各项须同时成立：', ''])
    for clause in alternatives:
        literals = []
        for index, value in clause:
            test = '未发生' if value is None else '= ' + _code(json.dumps(value, ensure_ascii=False))
            literals.append(f'E{index + 1} {test}')
        lines.append('- ' + ' 且 '.join(literals))
    return lines


def _press(button):
    command = button['step']['command']
    if command == 'Wait':
        return '等待（Wait）', '—'
    confirm = command == 'Confirm'
    cast = (button['binding'] if confirm else command)['Cast']
    prefix = '确认（Confirm，绑定）' if confirm else ''
    skill = _KINDS.get(cast['kind']) or _code(cast['kind'])
    action = f"{prefix}{_unit(cast['actor'])} · {skill} {_code(cast['skill_key'])}"
    return action, '、'.join(map(_unit, cast['targets'])) or '无指定目标'


def _timeline(axis):
    if not axis['buttons']:
        return ['固定串为空（0 键）。']
    lines = ['**固定操作**（每行按一次，所有历史同串；AV 仅列实际成功提交时观测到的范围）', '',
             '| 键 | 总 AV | 波次 / 回合 / 窗口 | 输入 | 目标（原顺序） |', '|---:|---:|---|---|---|']
    windows = axis.get('windows')
    for i, button in enumerate(axis['buttons']):
        anchor = button['step']['anchor']
        window = windows[i] if windows else None
        time = '未观测'
        if window:
            lo, hi = window['min_av'], window['max_av']
            time = str(lo) if lo == hi else f'{lo}–{hi}'
        kind = _WINDOWS.get(anchor['window']) or _code(anchor['window'])
        where = f"W{anchor['wave']} / T{anchor['turn']} / {kind} · {_unit(anchor['actor'])}"
        action, targets = _press(button)
        lines.append(f'| {i + 1} | {time} | {where} | {action} | {targets} |')
    return lines


def _axis(index, axis, target, conditioned):
    price = axis['price']
    status = _RESULTS[price['status']]
    joint = _bounds(price['low'], price['high'])
    pending = price.get('has_unknown', price['unknown'])
    unknown = _pct(price['unknown'])
    if pending and not price['unknown']:
        unknown = '正但低于显示精度'
        joint = '约 ' + joint
    lines = [f"### 轴 {index} · {status} · {len(axis['buttons'])} 键", '',
             f"**联合成功率：{joint}**；未决质量：{unknown}。"]
    if price.get('av') is not None:
        note = '（仍有未决，这是已证上界，不保证最快）' if pending else ''
        lines.append(f"达到门槛的最早已证总 AV：**{price['av']}**{note}。")
    if conditioned:
        conditional = price.get('conditional')
        detail = _pct(conditional) if conditional is not None else '不可确定或分母为零'
        lines.append(f"不加硬条件时的成功率：{_bounds(*price['natural'])}；条件成立率：{_bounds(*price['evidence'])}；"
                     f"条件成功率：{detail}（仅诊断，不作判定）。")
    if axis.get('prediction'):
        pred = axis['prediction']
        scope = '未编码硬条件，不能视为联合达标率；' if conditioned else ''
        lines.append(f"裸网预测（非验收）：{scope}成功率 {_pct(pred['p'])}，总 AV {pred['av']:.4g}。")
    lines.extend(['', *_timeline(axis), ''])
    if price['times']:
        lines.extend(['**已证胜局**（满足耗轮和硬条件；超时档不计入联合成功率）', '',
                      '| 总 AV | 原生耗轮（分项 = 合计） | 原始质量 | 时限 |', '|---:|---:|---:|---|'])
        for row in price['times']:
            turns = row['turns']
            detail = ' + '.join(map(str, turns))
            timing = '时限内' if row['av'] <= target['av'] else '超时'
            lines.append(f"| {row['av']} | {detail} = {sum(turns)} | {_pct(row['mass'])} | {timing} |")
        lines.append('')
    lines.extend([*_certificate(price), ''])
    return lines


def render(report: dict) -> str:
    config, target = report['config'], report['target']
    condition, stats = report.get('condition'), report.get('stats', {})
    axes = report['axes']
    lines = ['# 固定操作轴 · 4.8.0', '']
    if 'stageId' in config:
        mode = config.get('endgame', {}).get('mode', '—')
        lines.append(f"- 关卡：{_code(config['stageId'])} · {_code(mode)}")
    roster = [_unit(f"UID_{a['id']}") for a in config.get('avatars', [])]
    if roster:
        lines.append('- 队伍（站位顺序）：' + '、'.join(roster))
    if opening := config.get('preBattle'):
        order = ' → '.join(roster[i] for i in opening['techniqueOrder']) or '无'
        lines.append(f"- 入场配置：秘技 {order}；主动攻击 {roster[opening['attackerSlot']]}。")
    lines.append(f"- 要求：联合成功率 ≥ **{_pct(target['alpha'])}**，总 AV ≤ **{target['av']}**，"
                 f"原生总耗轮 ≤ **{target['cycles']}**。")
    if condition:
        lines.append('- 硬条件：' + _condition(condition))
        lines.append('- 搜索定价和冷验均计入硬条件；v0 裸网不编码该条件，不能据此改键。')
    if 'focus_limit' in stats:
        lines.append('- 主动随机提案（focus）只影响探索，不是硬条件；冷验撤除全部探索锁。')
    if 'model' in stats:
        source = '均匀先验' if stats['model'] == 'uniform' else _code(stats['model'])
        lines.append(f'- 策略来源：{source}')
    if stats.get('method') == 'beam':
        focus = '启用' if stats['focus'] else '关闭'
        lines.append(f"- 无网束搜索：每层保留至多 {stats['width']} 个前缀，最多 {stats['depth']} 键，"
                     f"至多冷验 {stats['verify_limit']} 串。探索锁{focus}，冷验始终撤锁。")
    elif stats.get('method') == 'lookahead':
        lines.append(f"- 无网单步前瞻：最多尝试 {stats['attempts']} 路，每路最多 {stats['depth']} 键。")
    elif 'simulations' in stats:
        method = 'PUCT 搜索' if stats['simulations'] else '无树单走'
        lines.append(f"- {method}：每根模拟 {stats['simulations']} 次，最多 {stats['depth']} 键。")
    if 'verify_cap' in stats:
        lines.append(f"- 初始分裂预算 {stats['cap']}，每轴冷验预算 {stats['verify_cap']}。")
    elif 'cap' in stats:
        lines.append(f"- 每轴冷验分裂预算：{stats['cap']}。")
    lines.extend(['', '成功要求原生获胜、全员生还、时限和耗轮合规，并同时满足所列硬条件。'
                  '联合概率以全部历史为分母；未决不是失败。百分比可能舍入，卡线以精确判定 `status` 为准。', ''])
    if not axes:
        lines.append('本次预算内没有可复核的候选，不能据此推断无解。')
    else:
        for status, label in _RESULTS.items():
            group = [(i, axis) for i, axis in enumerate(axes, 1) if axis['price']['status'] == status]
            if group:
                lines.extend([f'## {label}（{len(group)} 条）', ''])
                for i, axis in group:
                    lines.extend(_axis(i, axis, target, condition is not None))
        lines.append('完整锚点、确认绑定及条件证书见同目录 `report.json`。')
    return '\n'.join(lines) + '\n'
