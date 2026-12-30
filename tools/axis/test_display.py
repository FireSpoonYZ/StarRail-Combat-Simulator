"""Synthetic Chinese report checks; no kernel, model or private data needed."""

from copy import deepcopy
import unittest

from display import render


def report():
    target = {'alpha': .7, 'av': 56, 'cycles': 1}
    config = {'avatars': [{'id': 1506}, {'id': 1501}], 'stageId': 100,
              'preBattle': {'techniqueOrder': [1, 0], 'attackerSlot': 0}}
    anchor = {'actor': 'UID_1501', 'wave': 2, 'turn': 4, 'window': 'Insert',
              'source': {'Insert': 'source_only_in_json'}}
    cast = {'Cast': {'actor': 'UID_1506', 'kind': 'Ultimate', 'skill_key': 'Skill03',
                     'targets': ['e|1', 'e2', 'e2']}}
    buttons = [{'step': {'anchor': anchor, 'command': command},
                'binding': cast if command == 'Confirm' else None}
               for command in ['Wait', cast, 'Confirm', 'Confirm']]
    draw = {'kind': 'Crit', 'actor': 'UID_1501', 'target': 'e2', 'wave': 2, 'turn': 4,
            'ability': 'ability', 'attack': 5, 'path': [1], 'spawn': 2, 'target_spawn': 0, 'occurrence': 0}
    event = {'after': 2, 'id': draw}
    condition = {'and': [{'must': dict(event, values=['true'])},
                         {'not': {'if': dict(event, values=['false'])}}]}
    price = {'status': 'pass', 'low': .75, 'high': .75, 'unknown': 0, 'av': 56,
             'natural': [.875, .875], 'evidence': [.75, .75], 'conditional': 1,
             'times': [{'av': 56, 'mass': .75, 'turns': [0, 1]}, {'av': 57, 'mass': .1, 'turns': [0, 0]}],
             'explanation': {'events': [event, {'after': 3, 'id': dict(draw, path=[2])}],
                             'any_of': [[[0, 'true'], [1, None]], [[1, 'null']]]}}
    axis = {'buttons': buttons, 'price': price, 'prediction': {'p': .9, 'av': 42},
            'windows': [{'min_av': 0, 'max_av': 0}, {'min_av': 3, 'max_av': 5}, None, None]}
    return {'config': config, 'target': target, 'condition': condition, 'axes': [axis],
            'stats': {'model': 'trained.npz', 'cap': 16, 'verify_cap': 128, 'depth': 20,
                      'simulations': 0, 'focus_limit': 2}}


class DisplayTests(unittest.TestCase):
    def test_keeps_order_multiplicity_and_bindings(self):
        raw = report()
        snapshot = deepcopy(raw)
        text = render(raw)
        self.assertEqual(raw, snapshot)
        self.assertIn('trained.npz', text)
        self.assertIn('秘技 火花 `UID_1501` → 银狼 LV.999 `UID_1506`', text)
        self.assertIn('| 1 | 0 | W2 / T4 / 插入', text)
        self.assertIn('| 2 | 3–5 |', text)
        self.assertIn('| 3 | 未观测 |', text)
        self.assertEqual(text.count('等待（Wait）'), 1)
        self.assertEqual(text.count('确认（Confirm，绑定）'), 2)
        self.assertEqual(text.count('终结技 `Skill03`'), 3)
        self.assertEqual(text.count(r'`e\|1`、`e2`、`e2`'), 3)
        self.assertNotIn('source_only_in_json', text)

    def test_verified_conditions_and_diagnostic_times(self):
        text = render(report())
        for fragment in ('联合成功率：75%', '裸网预测（非验收）', '未编码硬条件，不能视为联合达标率',
                         '不能据此改键', '只影响探索，不是硬条件', '原生总耗轮 ≤ **1**', '必须出现', '若出现',
                         '非（', '条件成立率：75%', '条件成功率：100%', 'E1 = `"true"` 且 E2 未发生',
                         'E2 = `"null"`', '| 56 | 0 + 1 = 1 | 75% | 时限内 |', '| 57 | 0 + 0 = 0 | 10% | 超时 |'):
            self.assertIn(fragment, text)

    def test_unknown_is_not_a_certificate_and_status_is_not_recomputed(self):
        raw = report()
        raw['axes'][0]['price'].update(unknown=.25, high=1.)
        first = deepcopy(raw['axes'][0])
        first['price'].update(status='unknown', low=.5, high=.75, av=None)
        last = deepcopy(first)
        last['price'].update(status='fail', low=.7, high=.7, unknown=0., explanation=None)
        raw['axes'] = [first, raw['axes'][0], last]
        text = render(raw)
        self.assertLess(text.index('轴 2 · 已达标'), text.index('轴 1 · 未决'))
        self.assertIn('轴 3 · 未达标', text)
        self.assertIn('已证上界', text)
        self.assertIn('[50%, 75%]', text)
        self.assertNotIn('E1 =', text)

    def test_positive_unresolved_mass_below_display_precision(self):
        raw = report()
        raw['axes'][0]['price'].update(has_unknown=True, unknown=0., low=1., high=1.)
        text = render(raw)
        self.assertIn('联合成功率：约 100%', text)
        self.assertIn('未决质量：正但低于显示精度', text)
        self.assertIn('已证上界', text)
        self.assertNotIn('E1 =', text)
        self.assertIn('卡线以精确判定 `status` 为准', text)

    def test_method_and_cold_budget_are_not_inferred_from_hot_cap(self):
        data = report()
        for options, label in ((dict(simulations=0), '无树单走'), (dict(simulations=3), 'PUCT 搜索'),
                               (dict(method='lookahead', attempts=3), '无网单步前瞻'),
                               (dict(method='beam', width=14, verify_limit=16, focus=True), '无网束搜索')):
            data['stats'] = dict(depth=24, cap=12, verify_cap=512, **options)
            text = render(data)
            self.assertIn(label, text)
            self.assertIn('初始分裂预算 12，每轴冷验预算 512', text)
            self.assertNotIn('每轴冷验分裂预算：12', text)
        data['stats'] = {'verified': 1, 'cap': 4096}
        self.assertIn('每轴冷验分裂预算：4096', render(data))

    def test_constant_certificates_and_empty_result(self):
        raw = report()
        raw['condition'] = None
        axis = raw['axes'][0]
        axis.update(buttons=[], windows=[])
        axis['price']['explanation'] = {'events': [], 'any_of': [[]]}
        self.assertIn('恒真', render(raw))
        axis['price']['explanation']['any_of'] = []
        self.assertIn('恒假', render(raw))
        raw['axes'] = []
        self.assertIn('不能据此推断无解', render(raw))


if __name__ == '__main__':
    unittest.main()
