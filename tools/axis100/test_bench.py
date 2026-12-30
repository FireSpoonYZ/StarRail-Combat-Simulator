"""Offline contract checks for cold receipt timing, failures and same-string labels."""

from pathlib import Path
import tempfile
import unittest
from unittest.mock import patch

import bench


TARGET = dict(alpha=.8, av=180, cycles=0)


def button(n):
    anchor = dict(wave=1, turn=1, actor='A', spawn=1, action=n, window='Primary', occurrence=0, source='Turn')
    return dict(step=dict(anchor=anchor, command='Wait'), binding=None)


def frame(n=0, *, av=80, status='win'):
    return dict(rows=[dict(w=1, at=n, trail=[], status=status, view=0, av=av, turns=[0])], points=[],
                windows=[dict(min_av=10, max_av=10)] * n, views=[{}], menus=[[button(1)]],
                stats=dict(seconds=.01, chances=0, submitted=n, replayed=n, resumed=0))


class FakeKernel:
    def load(self, config):
        self.config = config

    def probe(self, buttons, *, cap, focus=(), detail=True, cold=False):
        if cold and focus:
            raise AssertionError('locked')
        return frame(len(buttons), status='menu' if not buttons else 'win', av=80 if buttons == [button(1)] else 60)


class BenchTest(unittest.TestCase):
    def setUp(self):
        directory = tempfile.TemporaryDirectory()
        self.addCleanup(directory.cleanup)
        self.out = Path(directory.name) / 'bench'
        self.args = bench.arguments(['--arms', 'uniform', '--top', '1', '--wall', '3', '--probes', '1',
                                     '--out', str(self.out)])

    def test_replays_from_empty_and_reports_real_costs(self):
        task = dict(name='dev-0', split='dev', target=TARGET, team='abc', stratum='combo', config={})
        row = bench._trial(self.args, FakeKernel(), task, 'uniform', None)
        self.assertEqual((row['any'], row['verified'], row['audited']), ('pass', 1, 1))
        self.assertEqual(row['bounded']['probes']['any'], 'no_axis')
        self.assertEqual(row['bounded']['seconds']['any'], 'pass')
        summary = bench.summarize([row])
        self.assertEqual(summary['transfer']['uniform']['qualified_inputs'], 1)
        self.assertEqual(summary['all']['uniform']['regret']['total'], 0)

    def test_invalid_view_in_search_cold_or_audit_is_never_a_label(self):
        class Bad(FakeKernel):
            calls = 0

            def probe(self, *args, **kwargs):
                f = super().probe(*args, **kwargs)
                self.calls += 1
                f['views'] = [{'units': [{'max_hp': -3 if self.calls == at else 0}]}]
                f['stats']['chances'] = 3
                return f

        ok = dict(name='dev-ok', split='dev', target=TARGET, team='abc', stratum='combo', config={})
        valid = bench._trial(self.args, FakeKernel(), ok, 'uniform', None)
        for at in (1, valid['probes'], valid['probes'] + 1):
            task = dict(ok, name=f'dev-{at}')
            row = bench._trial(self.args, Bad(), task, 'uniform', None)
            self.assertEqual((row['any'], row['first_low'], row['qualified_axes']), ('invalid_view', None, 0))
            self.assertEqual(row['probes'], min(at, valid['probes']))
            self.assertEqual(row['chances'] + row.get('audit_chances', 0), at * 3)
            self.assertEqual(row['phase'], 'audit' if at > valid['probes'] else 'search')
            bench._promotion_row(self.out, task, 'uniform', row)
            paired = bench._paired([valid, row, dict(valid, task=task['name'], arm='beam')])
            self.assertEqual((paired['excluded'], paired['n']), ([task['name']], 1))
            self.assertEqual(bench.summarize([valid, row])['all']['uniform']['any']['invalid_view'], 1)
            self.assertEqual(list(paired['groups']['all']), ['uniform'])

    def test_late_winner_does_not_displace_early_winner_in_bounded_arm(self):
        self.out.mkdir()
        k = FakeKernel()
        with patch.object(bench, 'perf_counter', side_effect=[0., .5, 2., 8.]):
            meter = bench.Meter(k)
            meter.probe([button(1)], cap=128, cold=True)
            late = meter.probe([button(2)], cap=128, cold=True)
            meter.finish()
        report = dict(config={}, condition=None, target=TARGET, stats={},
                      axes=[dict(buttons=[button(2)], windows=late['windows'], price=bench.price(late, TARGET))])
        audit, bounded = bench._audit(self.args, bench._Audit(k, self.out), self.out, meter, report)
        self.assertEqual(len(audit), 2)
        for limit in ('seconds', 'probes'):
            self.assertEqual(bounded[limit]['keys'], [bench._digest([button(1)])])
        self.assertEqual(audit[1]['completed'], dict(seconds=2., probes=1))
        report['axes'][0]['price']['low'] = 0.
        with self.assertRaisesRegex(RuntimeError, '原始冷帧'):
            bench._audit(self.args, k, self.out, meter, report)

    def test_pending_loss_is_not_a_zero_label(self):
        q = bench.price(frame(1, status='budget'), TARGET)
        row = bench._outcomes([dict(buttons=[button(1)], price=q, prediction=dict(p=.9, av=10))])
        self.assertEqual((row['any'], row['p_error_min'], row['p_error_max']), ('unknown', 0., .9))
        self.assertIsNone(row['p_abs_error'])
        self.assertIsNone(row['av_abs_error'])
        self.assertIsNone(bench._outcomes([])['p_error_min'])
        defeat = bench.price(frame(1, status='loss'), TARGET)
        unqualified = bench._outcomes([dict(buttons=[button(2)], price=defeat, prediction=dict(p=.9, av=10))])
        self.assertEqual(unqualified['p_abs_error'], .9)
        self.assertIsNone(unqualified['av_abs_error'])

    def test_different_anchors_and_interrupted_task(self):
        q = bench.price(frame(1), TARGET)
        items = [dict(buttons=[button(i)], price=q) for i in (1, 2)]
        row = bench._outcomes(items)
        self.assertEqual((row['qualified_axes'], row['qualified_inputs']), (2, 1))
        task = dict(name='dev-0', split='dev', target=TARGET, team='abc', stratum='gear', config={})
        with patch.object(bench, '_solve', side_effect=RuntimeError('interrupted')):
            error = bench._trial(self.args, FakeKernel(), task, 'uniform', None)
        group = bench.summarize([error])['all']['uniform']
        self.assertEqual(group['any']['error'], 1)
        self.assertEqual((group['inference_seconds'], group['inference_seconds_n']), (None, 0))
        self.assertEqual(bench._bounded([error], self.args)['probes']['arms']['uniform']['any'], {'error': 1})

    def test_promotion_uses_common_av_and_verified_time_not_argument_order(self):
        def entry(name, when, bare, tree):
            rows = []
            for arm, avs in [('model_bare', bare), ('model_tree', tree)]:
                for task, av in enumerate(avs):
                    rows.append(dict(task=task, arm=arm, any='pass' if av is not None else 'unknown',
                                    stratum='combo' if task == 0 else 'stage', earliest_certified_av=av,
                                    probes=5, qualified_inputs=4))
            return dict(sha256=name, device='cuda', trained=f'2026-12-29T15:00:0{when}+00:00', rows=rows)
        new = entry('a', 3, [None, 2], [13, None])
        old = entry('z', 2, [None, 2], [13, None])
        challenger = entry('b', 1, [10, 5], [None, 1])
        result = bench._rank_candidates([new, old, challenger])
        self.assertEqual((result['promoted'], result['bare_champion']), ('z', 'b'))
        self.assertEqual(result['best_av'], {0: 10, 1: 1})
        self.assertEqual(result['candidates'][1]['score'], [2, 1, 1, 3, -4, -20])
        with self.assertRaises(ValueError):
            bench._rank_candidates([new, new])

    def test_promotion_rejects_quick_screen(self):
        self.out.mkdir()
        bench._write(self.out/'run.json', {'args': {'limit': 8}})
        bench._write(self.out/'summary.json', {})
        with self.assertRaisesRegex(ValueError, '非完整'):
            bench._candidate(self.out, [])

    def test_rejects_blind_or_locked_replay(self):
        with self.assertRaisesRegex(ValueError, '开发评测'):
            bench.evaluate(self.args, [dict(name='x', split='blind')])
        with self.assertRaisesRegex(RuntimeError, '临时锁'):
            bench.Meter(FakeKernel()).probe([], focus=[{}], cold=True)


if __name__ == '__main__':
    unittest.main()
