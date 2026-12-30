"""Offline rendering only: no policy, engine, data or archived solutions."""

from copy import deepcopy
from contextlib import redirect_stderr
from io import StringIO
import json
from pathlib import Path
import tempfile
import unittest

import player
from player import digest, render
from pricing import price
from test_bench import button
from test_search import DRAW, frame, TARGET


def sample():
    members = [dict(id=a, initialEnergyRatio=e) for a, e in [(1102, .75), (1309, .5), (1306, .5), (1303, .5)]]
    cfg = dict(avatars=members, initialBP=3, stageId=123, endgame=dict(mode='MEMORY_OF_CHAOS', groupId=1038, tierce=False),
               preBattle=dict(techniqueOrder=[2, 3], attackerSlot=0))
    wait = button(1)
    cast = dict(Cast=dict(actor='UID_1306', kind='Ultimate', skill_key='Skill31', targets=['X', 'Y', 'X']))
    buttons = [wait]
    for n in (1, 2):
        confirm = button(2)
        confirm['step']['anchor'].update(window='Confirm', source={'Confirm': dict(insert=None, step=2, press=n)})
        confirm['step']['command'] = 'Confirm'
        confirm['binding'] = cast
        buttons.append(confirm)
    draw = dict(after=0, id=DRAW, value='true')
    trace = [dict(action=dict(focus=draw), buttons_sha256=digest([]))]
    trace += [dict(action=dict(button=deepcopy(b)), buttons_sha256=digest(buttons[:i])) for i, b in enumerate(buttons)]
    stats = dict(verify_cap=128, trace=trace, selected_buttons_sha256=digest(buttons),
                 selected=dict(buttons_sha256=digest(buttons)), model_sha256='test')
    frames = [dict(min_av=1, max_av=2), dict(min_av=4, max_av=4), None]
    target = dict(TARGET, alpha=.5)
    axis = dict(buttons=buttons, windows=frames, price=price(frame(5, 'budget', at=3), target))
    return dict(config=cfg, axes=[axis], target=target, condition=None, stats=stats)


class PlayerTest(unittest.TestCase):
    def test_setup_binding_windows_and_unresolved_pass(self):
        report = sample()
        frozen = deepcopy(report)
        text = render(report, Path('有 空格/report.json'))
        self.assertEqual(report, frozen)
        for s in ('initialBP）：`3`', '槽 1 `UID_1102`', 'avatars[0]）：初能比例 75%', '秘技顺序：槽 3',
                  '→ 槽 4', '主动攻击：槽 1', '已达标 · 实走整串', '等待（Wait', '确认序号 2', '未观测',
                  '预算截断 40%', '机制未知 0%', '已证上界', '首键前', '暴击', '不能推断', '不作必需条件',
                  '只展示 `有 空格/report.json` 的原价', '未重新验价', '旧价不能沿用', '--exe', '--data',
                  "verify '有 空格/report.json' --cap 128", '不自动比较'):
            self.assertIn(s, text)
        self.assertEqual(text.count('确认（Confirm，绑定原技能）槽 3'), 2)
        self.assertEqual(text.count('`X` → `Y` → `X`'), 2)

    def test_compare_complete_trace_not_just_last_press(self):
        report = sample()
        sibling = deepcopy(report['axes'][0])
        sibling['buttons'][0]['step']['anchor']['spawn'] += 1
        report['axes'].append(sibling)
        text = render(report, 'original.json')
        self.assertIn('轴 1 · 已达标 · 实走整串', text)
        self.assertIn('轴 2 · 已达标 · 其他搜索串（兄弟）', text)
        self.assertIn('轴 1 实走探索提案', text.split('## 轴 2')[0])
        self.assertNotIn('实走探索提案', text.split('## 轴 2')[1])
        self.assertNotIn('实走探索提案', render(dict(report, axes=[sibling]), 'sibling.json'))
        report['stats']['trace'].insert(0, dict(buttons_sha256=digest([]), action={'stop': True}))
        with self.assertRaisesRegex(ValueError, 'STOP'):
            render(report, 'original.json')
        report['stats']['trace'].pop(0)
        report['stats']['trace'][1]['buttons_sha256'] = 'broken'
        with self.assertRaisesRegex(ValueError, '前缀'):
            render(report, 'original.json')
        report['stats'] = {'cap': 128}
        self.assertIn('实走归属未知', render(report, 'original.json'))

    def test_reject_stale_price_when_goal_or_status_contradicts_it(self):
        for target, change in [({'av': 4}, {}), ({'alpha': .9}, {}), ({}, {'av': None}),
                               ({}, {'av': 4}), ({}, {'status': 'fail'}), ({}, {'high': .4}),
                               ({}, {'times': [dict(av=5, turns=[1], mass=.6)]})]:
            with self.subTest(target=target, change=change), self.assertRaisesRegex(ValueError, 'verify'):
                report = sample()
                report['target'].update(target)
                report['axes'][0]['price'].update(change)
                render(report, 'edited.json')

    def test_rounded_bound_is_not_a_new_verdict(self):
        report = sample()
        report['target']['alpha'] = .6
        for outcome in ('loss', 'budget'):
            q = price(frame(5, outcome, at=3), report['target'])
            self.assertEqual(q['low'], .6)
            self.assertEqual(q['status'], 'fail' if outcome == 'loss' else 'unknown')
            report['axes'][0]['price'] = q
            self.assertNotIn('同串最早已证', render(report, 'rounded.json'))

    def test_conditional_display_and_support_not_a_prediction(self):
        r = sample()
        rule = {'if': dict(after=0, id=DRAW, values=['true'])}
        r['condition'] = {'and': [rule, {'not': {'must': dict(after=0, id=DRAW, values=['false'])}}]}
        r['axes'][0]['price'] = price(frame(5, 6, at=3), r['target'], r['condition'])
        text = render(r, 'test.json')
        for marker in ('未出现也满足', '非（', '必须出现', '未暴击', '条件成功率 100%（仅诊断', '仅部分历史', 'E1 ='):
            self.assertIn(marker, text)
        for states, expected in [((5,), '所有历史均已证'), (('loss',), '没有满足全部要求的历史')]:
            r['condition'] = None
            r['axes'][0]['price'] = price(frame(*states, at=3), r['target'])
            self.assertIn(expected, render(r, 'file.json'))

    def test_no_axis_no_invented_opening_and_invalid_data(self):
        r = sample()
        del r['config']['preBattle']
        text = render(dict(r, axes=[]), 'empty.json')
        self.assertIn('未指定 preBattle', text)
        self.assertIn('不代表无解', text)
        self.assertNotIn('axis.py verify', text)
        self.assertNotIn('实走探索提案', text)
        r['axes'][0]['price']['unknown_by_status']['off_focus'] = .1
        with self.assertRaisesRegex(ValueError, '锁外'):
            render(r, 'bad.json')
        r = sample()
        r['config']['preBattle']['attackerSlot'] = -1
        with self.assertRaisesRegex(ValueError, '越界'):
            render(r, 'bad.json')
        r = sample()
        r['axes'][0]['buttons'][1]['binding'] = None
        with self.assertRaisesRegex(ValueError, '绑定'):
            render(r, 'bad.json')

    def test_supplement_needs_verified_buttons_and_refuses_overwrite(self):
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            base, choice, high, out = (root / f for f in ('report.json', 'selection.json', 'extra.json', '手册.md'))
            report = sample()
            base.write_text(json.dumps(report), encoding='utf8')
            choice.write_text(json.dumps(dict(report, stats={'cap': 128, 'probe': 22})), encoding='utf8')
            report['stats'] = dict(cap=8192, model_sha256='test', source_sha256=player.sha(choice))
            report['axes'][0]['price'] = price(frame(5, 6, at=3), report['target'])
            high.write_text(json.dumps(report), encoding='utf8')
            unknown = render(report, high, original=base)
            self.assertIn('实走归属未知', unknown)
            self.assertNotIn('实走探索提案', unknown)
            decision = root / 'decision.json'
            proof = dict(reason='selected', cap=8192, selected_probe=22, report_sha256=player.sha(base))
            for name, value in [('reason', 'no_axis'), ('cap', 128), ('selected_probe', 21), ('report_sha256', 'bad')]:
                decision.write_text(json.dumps(proof | {name: value}), encoding='utf8')
                with self.assertRaisesRegex(ValueError, 'decision'):
                    render(report, high, original=base)
            decision.write_text(json.dumps(proof), encoding='utf8')
            argv = [str(high), '--original', str(base), '--out', str(out)]
            cfg = root / 'battle.json'
            cfg.write_text('{}', encoding='utf8')
            with redirect_stderr(StringIO()), self.assertRaises(SystemExit):
                player.main(argv + ['--config', str(cfg)])
            self.assertFalse(out.exists())
            cfg.write_text(json.dumps(report['config']), encoding='utf8')
            player.main(argv + ['--config', str(cfg)])
            text = out.read_text(encoding='utf8')
            self.assertIn('实走整串', text)
            self.assertIn('--cap 8192', text)
            with redirect_stderr(StringIO()), self.assertRaises(SystemExit):
                player.main(argv)
            self.assertEqual(out.read_text(encoding='utf8'), text)
            report['axes'][0]['buttons'].reverse()
            with self.assertRaisesRegex(ValueError, '完整按钮'):
                render(report, high, original=base)
            choice.write_text('{}', encoding='utf8')
            with self.assertRaisesRegex(ValueError, '摘要'):
                render(report, high, original=base)


if __name__ == '__main__':
    unittest.main()
