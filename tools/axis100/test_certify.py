"""Post-search certification: no new keys, hidden paths, changed targets or backdated prices."""

import json
import os
from pathlib import Path
import tempfile
import unittest
from unittest.mock import patch

import certify
from certify import axis, axis100, select
from test_axis100 import FakePolicy
from test_bench import button
from test_search import DRAW, TARGET, frame


def trial(probe, *outcomes):
    return dict(frame=frame(*outcomes, at=1), probes=probe, buttons=[button(probe)])


class SelectionTests(unittest.TestCase):
    def setUp(self):
        self.base = dict(target=TARGET, condition=None, axes=[{'price': {'status': 'unknown'}}])

    def test_order_uses_exact_positive_success_then_budget_leaves_then_physical_probe(self):
        one = trial(6, 5, 'budget')
        two = trial(7, 5, 'budget')
        lower = trial(1, 'budget', 4)
        more = trial(4, 5, 'budget')
        more['frame']['points'].append(dict(after=1, id=dict(DRAW, path=[7]), candidates=[
            dict(value='x', probability=.5), dict(value='y', probability=.5)]))
        cut = more['frame']['rows'].pop()
        more['frame']['rows'].extend(dict(cut, trail=cut['trail']+[[1, i]], w=.2) for i in range(2))
        reason, chosen = select([lower, two, more, one], self.base)
        self.assertEqual(reason, 'selected')
        self.assertIs(chosen, one)
        # Both original .6 and .4 are IEEE-754 weights; the .6 side is strictly below the decimal threshold.
        self.base['target'] = dict(TARGET, alpha=.6)
        self.assertIs(select([one], self.base)[1], one)

    def test_gap_is_not_budget_and_late_wins_cannot_trigger_a_second_search(self):
        cold = [trial(1, 5, 'unknown'), trial(2, 21, 'budget'), trial(3, 'loss', 'budget')]
        self.assertEqual(select(cold, self.base), ('no_eligible', None))
        self.assertEqual(select([], dict(self.base, axes=[])), ('no_axis', None))
        self.base['axes'][0]['price']['status'] = 'pass'
        self.assertEqual(select([trial(4, 5, 'budget')], self.base), ('already_passed', None))
        with self.assertRaisesRegex(RuntimeError, 'off_focus'):
            certify._support(frame('off_focus'), TARGET, None)

    def test_compound_hard_condition_can_exclude_budget_mass_or_remain_open(self):
        seen = {'must': dict(after=0, id=DRAW, values=['true'])}
        future = {'must': dict(after=1, id=dict(DRAW, path=[4]), values=['false'])}
        only_seen = {'and': [seen, {'not': future}]}
        early = trial(1, 4, 'budget')
        self.assertIsNone(select([early], dict(self.base, condition=only_seen))[1])
        either = {'or': [only_seen, future]}
        self.assertIs(select([early], dict(self.base, condition=either))[1], early)
        self.assertIsNone(select([early], dict(self.base, condition=future))[1])


class Kernel:
    def __init__(self):
        self.calls = []
        self.loads = []

    def __enter__(self):
        return self

    def __exit__(self, *args):
        pass

    def load(self, config):
        self.loads.append(config)

    def probe(self, buttons, *, cap, focus=(), detail, cold):
        self.calls.append((buttons, cap, list(focus), cold))
        if not buttons:
            f = frame([button(1), button(2)])
        else:
            f = frame(5, 7 if cap == certify.CERTIFY_CAP else 'budget', at=len(buttons))
        f.update(windows=[dict(min_av=1, max_av=2)] * len(buttons))
        f['stats'].update(replayed=1, resumed=0, submitted=len(buttons), seconds=.001)
        return f


class DeploymentTests(unittest.TestCase):
    def setUp(self):
        tmp = tempfile.TemporaryDirectory()
        self.addCleanup(tmp.cleanup)
        root = Path(tmp.name)
        self.out = root/'trial'
        game, model, rule = root/'game.json', root/'net.pt', root/'rule.json'
        game.write_text('{}', encoding='utf8')
        model.write_bytes(b'synthetic')
        self.rule = {'if': dict(after=0, id=DRAW, values=['true', 'false'])}
        rule.write_text(json.dumps(self.rule), encoding='utf8')
        self.argv = ['search', str(game), '--model', str(model), '--out', str(self.out),
                     '--condition', str(rule), '--focus-limit', '0']

    def execute(self, args, kernel):
        with patch.dict(os.environ), patch.object(axis100, 'Kernel', return_value=kernel), \
                patch.object(axis100, 'load_policy', return_value=FakePolicy()):
            certify.main(args)

    def test_bare_uses_only_its_actual_string_and_both_reports_replay_with_v0(self):
        kernel = Kernel()
        self.execute(self.argv + ['--simulations', '0'], kernel)
        low = axis.read_json(self.out/'report.json')
        high = axis.read_json(self.out/'supplement/report.json')
        self.assertEqual((low['axes'][0]['price']['status'], high['axes'][0]['price']['status']), ('unknown', 'pass'))
        self.assertEqual(low['axes'][0]['prediction'], high['axes'][0]['prediction'])
        self.assertEqual(len(kernel.loads), 2)
        self.assertEqual(kernel.calls[-2:], [(low['axes'][0]['buttons'], cap, [], True) for cap in (128, 8192)])
        self.assertEqual(high['stats']['submitted'], 1)
        self.assertEqual(high['stats']['probes'], 1)
        self.assertEqual(high['axes'][0]['price']['av'], 7)
        for report, path, cap in [(low, 'report.json', '128'), (high, 'supplement/report.json', '8192')]:
            args = axis.parser().parse_args(['verify', str(self.out/path), '--cap', cap, '--out', 'unused'])
            replay = axis.verify(args, Kernel())
            self.assertEqual(replay['condition'], self.rule)
            for k in ('price', 'buttons', 'windows'):
                self.assertEqual(replay['axes'][0][k], report['axes'][0][k])

    def test_guided_preserves_the_original_search_and_adds_only_one_replay(self):
        kernel = Kernel()
        self.execute(['--guided', *self.argv], kernel)
        report = axis.read_json(self.out/'report.json')
        self.assertEqual(report['stats']['method'], 'guided')
        self.assertEqual(report['stats']['probes'] + 1, len(kernel.calls))
        self.assertEqual(sum(cap == 8192 for _, cap, *_ in kernel.calls), 1)
        self.assertEqual(kernel.calls[-1][0], next(b for b, _, _, cold in kernel.calls if cold))
        self.assertNotIn('PUCT', (self.out/'report.md').read_text(encoding='utf8'))
        self.assertNotIn('prediction', axis.read_json(self.out/'supplement/report.json')['axes'][0])

    def test_rejects_broken_supplement_and_preserves_original_evidence(self):
        class Bad(Kernel):
            def probe(self, buttons, **kwargs):
                f = super().probe(buttons, **kwargs)
                if kwargs['cap'] == 8192:
                    f['views'] = [{'units': [{'max_hp': -1}]}]
                return f
        with self.assertRaises(SystemExit):
            self.execute(self.argv + ['--simulations', '0'], Bad())
        self.assertTrue((self.out/'selection.json').exists())
        self.assertFalse((self.out/'supplement').exists())
        self.assertEqual(axis.read_json(self.out/'report.json')['axes'][0]['price']['status'], 'unknown')


if __name__ == '__main__':
    unittest.main()
