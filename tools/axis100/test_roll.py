"""No index or existing solutions; exercise the real beam rank, records and pricing."""

from copy import deepcopy
import gzip
from hashlib import sha256
import json
from pathlib import Path
import sys
from tempfile import TemporaryDirectory
from types import SimpleNamespace
import unittest
from unittest.mock import patch

import bridge
from test_beam import menu
from test_search import A, B, DRAW, Kernel, TARGET, frame
from records import digest, iter_records, labels, read_record, record_key, samples, validate_record, write_record
from roll import _CheckedProbes, _InvalidView, _order, collect, collect_tree, _planned, write_effects
from tree import solve


TASK = dict(name='synthetic', split='train', team='pair', config={}, target=TARGET)
BUDGET = dict(seed=480, width=2, depth=3, cap=8, verify_cap=128, verify_limit=4)


def play(evaluate, task=TASK, **kwargs):
    k = Kernel(evaluate)
    records, stats = collect(k, task, **{**BUDGET, **kwargs})
    assert stats['probes'] == len(k.calls) and all(not pins for _, _, pins, _ in k.calls)
    return records, stats


def siblings(buttons, cap, pins):
    if not buttons:
        return menu([A, B])
    if len(buttons) == 1:
        return menu([A, B], at=1)
    if buttons[0] == B:
        return frame('loss', at=2)
    if buttons[-1] == A:
        return frame(7, 12 if cap == 128 else 6, at=2)
    return frame(5, 'loss', at=2)


class RollTests(unittest.TestCase):
    def test_cold_clock_and_probability_follow_each_selected_path(self):
        records, stats = play(siblings)
        self.assertEqual(stats['verified'], 3)
        for record in records:
            validate_record(record)
            self.assertEqual([s['actions'][s['chosen']]['button'] for s in record['steps']], record['buttons'])
            self.assertTrue(all(len(s['tested']) == len(s['actions']) == 2 for s in record['steps']))
            self.assertTrue(all(s['visits'] is None for s in record['steps']))
        self.assertEqual([labels(r) for r in records], [(1., 12), (.6, None), (0., None)])
        for step in records[0]['steps']:
            self.assertAlmostEqual(step['pi'][step['chosen']], .95)
        self.assertTrue(all(s['pi'] is None for r in records[1:] for s in r['steps']))

    def test_unresolved_pass_and_cutoffs_are_not_targets(self):
        rows, _ = play(lambda b, c, p: frame(8, 'budget', at=1) if b else menu([A]),
                       dict(TASK, target=dict(TARGET, alpha=.5)))
        self.assertEqual(rows[0]['price']['status'], 'pass')
        self.assertEqual(labels(rows[0]), (None, None))
        self.assertIsNone(rows[0]['steps'][0]['pi'])
        rows, stats = play(lambda b, c, p: menu([A, B], at=len(b)), depth=1)
        self.assertEqual((rows, stats['unfinished']), ([], 1))
        with self.assertRaisesRegex(ValueError, 'train'):
            play(siblings, dict(TASK, split='dev'))
        with self.assertRaises(ValueError):
            _order([dict(TASK, split='blind')])

    def test_budget_retries_and_trace_counts(self):
        trace = []
        rows, stats = play(lambda b, c, p: frame(5, at=1) if b else menu([A]) if c > 8 else frame('budget'),
                           trace=trace)
        self.assertEqual([r['phase'] for r in trace], ['hot', 'retry', 'hot', 'cold'])
        self.assertEqual((stats['retries'], stats['rescued'], stats['budget_empty']), (1, 1, 1))
        self.assertEqual(trace[-1]['parent_sha256'], trace[0]['buttons_sha256'])
        self.assertEqual(trace[-1]['buttons_sha256'], digest(rows[0]['buttons']))
        self.assertEqual(trace[-1]['status'], {'win': 1})

    def test_hard_condition_keeps_original_denominator(self):
        condition = {'must': dict(after=0, id=DRAW, values=['false'])}
        records, _ = play(siblings, dict(TASK, condition=condition, target=dict(TARGET, alpha=.35)))
        self.assertEqual(labels(records[0]), (.4, 12))
        self.assertEqual(records[0]['price']['natural'], [1., 1.])
        self.assertNotEqual(record_key(records[0]), record_key(dict(records[0], condition=None)))

    def test_witness_pins_observed_draws_and_cold_unpins_the_full_string(self):
        def evaluate(buttons, cap, pins):
            yes, no = (5, 12) if buttons else ([A, B], [A])
            return menu(yes, 'off_focus' if pins else no, at=len(buttons))

        k = Kernel(evaluate)
        records, stats = collect(k, TASK, focus_limit=8, **BUDGET)
        self.assertEqual(stats['hints'], 1)
        self.assertEqual([len(pins) for _, _, pins, _ in k.calls], [0, 1, 1, 1, 0, 0])
        r = records[0]
        validate_record(r)
        self.assertEqual(labels(r), (1., 12))
        self.assertIsNone(r['steps'][0]['pi'])
        self.assertEqual(r['steps'][1]['focus'], [r['steps'][0]['actions'][0]['focus']])
        self.assertEqual(k.calls[-1][2], ())
        self.assertEqual(r['cold']['rows'][1]['status'], 'win')

    def test_invalid_public_view_is_quarantined_before_training_even_off_path(self):
        def evaluate(buttons, cap, pins):
            f = menu([A, B], at=len(buttons))
            f['views'][0]['units'][0]['max_hp'] = -1 if buttons == [B] else 0
            return f

        k = _CheckedProbes(Kernel(evaluate))
        with self.assertRaises(_InvalidView):
            collect(k, TASK, **BUDGET)
        self.assertEqual(k.cost['probes'], 3)
        self.assertEqual(k.invalid['buttons'], [B])
        self.assertEqual(k.invalid['frame']['views'][0]['units'][0]['max_hp'], -1)

    def test_effects_keep_unfinished_without_policy_or_value_and_never_leak_as_records(self):
        def evaluate(buttons, cap, pins):
            if buttons and cap == 8:
                return frame('budget', at=len(buttons))
            f = menu([A, B], at=len(buttons))
            f['views'][0].update(confirmation=A['binding'], legal=['Confirm'], units=[], extra='not exported')
            return f

        k = _CheckedProbes(Kernel(evaluate), effects=True)
        (record,), stats = collect(k, TASK, **dict(BUDGET, depth=1), keep_prefix=True)
        self.assertEqual((labels(record), stats['unfinished'], stats['retries']), ((None, None), 1, 2))
        self.assertIsNone(record['steps'][0]['pi'])
        self.assertIsNone(record['price'])
        with TemporaryDirectory() as tmp:
            directory = Path(tmp)
            sha = write_record(directory / '00.json.gz', record)
            side = k.sidecar(record, sha)
            info = write_effects(directory, '00', side)
            path = directory / info['path']
            self.assertEqual(sha256(path.read_bytes()).hexdigest(), info['sha256'])
            self.assertEqual(json.loads(gzip.decompress(path.read_bytes())), side)
            self.assertEqual((side['record_sha256'], info['children']), (sha, 2))
            self.assertEqual([z['button_sha256'] for z in side['children']], [digest(A), digest(B)])
            for item in side['children']:
                self.assertEqual([x['cap'] for x in item['attempts']], [8, 16])
                self.assertEqual(item['tested']['statuses'], {'menu': 1})
                self.assertIsNone(item['visits'])
                self.assertNotIn('detail', item['child']['rows'][0])
                self.assertNotIn('extra', item['child']['views'][0])
                self.assertEqual(item['child']['menus'], [[A, B]])
            with self.assertRaises(FileExistsError):
                write_effects(directory, '00', side)
            self.assertEqual(list(iter_records(directory)), [record])
        with self.assertRaisesRegex(ValueError, 'parent frame'):
            k.sidecar(deepcopy(record), sha)

    def test_effects_capture_only_visited_hot_tree_buttons_and_diagnose_cold_stop(self):
        def evaluate(buttons, cap, pins):
            if len(buttons) == 0:
                return frame([A])
            if len(buttons) == 1:
                f = frame([A, B], 'budget', at=1)
                f['views'][0].update(confirmation=A['binding'], legal=['Confirm'], units=[], av=1, bp=3)
                return f
            return frame('loss', at=2)

        k = _CheckedProbes(Kernel(evaluate), effects=True)
        task = dict(TASK, config=next({'n': n} for n in range(10) if int(digest({'n': n})[:8], 16) % 10))
        (r,), stats = collect_tree(k, task, None, None, simulations=3, cap=8, verify_cap=128,
                                   depth=2, batch_size=4, focus_limit=0, seed=6)
        side = k.sidecar(r, 'dry')
        self.assertEqual(stats['probes'], len(k.kernel.calls))
        self.assertEqual(len(side['children']), 3)
        self.assertIsNone(side['children'][0]['visits'])
        stops = [d for d in side['diagnostic'] if d['kind'] == 'stop']
        self.assertEqual(len(stops), 1)
        for d in side['diagnostic']:
            call = k.kernel.calls[d['attempts'][-1]['probe_i'] - 1]
            self.assertEqual(call[3], d['kind'] == 'stop')
            self.assertEqual(call[1], 128 if call[3] else 8)
        self.assertTrue(all(d['kind'] == 'button' or d in stops for d in side['diagnostic']))
        k = _CheckedProbes(Kernel(evaluate), effects=True)
        (r,), _ = collect_tree(k, task, None, None, simulations=1, cap=8, verify_cap=128,
                               depth=2, batch_size=4, focus_limit=0, seed=6)
        self.assertEqual(len(k.sidecar(r, 'dry')['diagnostic']), 2)

    def test_order_is_round_robin_with_offset_restart(self):
        second = dict(TASK, team='b', name='b')
        late = dict(TASK, name='late')
        self.assertEqual(_order([TASK, late, second]), [TASK, second, late])


class RecordTests(unittest.TestCase):
    def setUp(self):
        self.r = play(siblings)[0][0]

    def test_file_roundtrip_no_overwrite_or_partial_reads(self):
        with TemporaryDirectory() as tmp:
            path = Path(tmp) / 'records' / '00.json.gz'
            sha = write_record(path, self.r)
            self.assertEqual(sha, sha256(path.read_bytes()).hexdigest())
            self.assertEqual(read_record(path), self.r)
            with self.assertRaises(FileExistsError):
                write_record(path, self.r)
            (path.parent / '01.json.gz.partial').write_bytes(b'ignored')
            self.assertEqual(list(iter_records(tmp)), [self.r])

    def test_raw_tree_actions_and_focus_records_roundtrip(self):
        class Policy:
            def encode(self, cfg, target, buttons, frame, actions, focus, **kwargs):
                return actions

            def predict_batch(self, batch):
                return [([10. if 'focus' in a else 1. for a in actions], .5, 10) for actions in batch]

        def evaluate(buttons, cap, focus):
            a, b = (7, 10) if buttons else ([A, B], [A])
            return frame(a, 'off_focus' if focus else b, at=len(buttons))

        for simulations in (0, 4):
            report = solve(Kernel(evaluate), {}, TARGET, Policy(), simulations=simulations, train=True)
            record = dict(report, source='tree', split='train', name='synthetic', seed=0)
            validate_record(record)
            self.assertEqual(labels(record), (1., 10))
            if not simulations:
                self.assertEqual(report['stats']['focus_chosen'], 1)
                self.assertTrue(all(s['pi'] is None and s['visits'] is None for s in report['steps']))
            else:
                self.assertTrue(any(s['visits'] for s in report['steps']))

    def test_t1_prior_capture_does_not_change_tree_or_replay(self):
        class Policy:
            def encode(self, cfg, target, buttons, frame, actions, focus, **kwargs):
                return actions

            def predict_batch(self, batch):
                return [([1. if i else 3. for i,_ in enumerate(actions)], .45, 10) for actions in batch]

        cfg = next({'test': n} for n in range(20) if int(digest({'test': n})[:8], 16) % 10)
        task = dict(TASK, config=cfg)
        budget = dict(simulations=4, depth=2, seed=1480, batch_size=4, focus_limit=2)
        for policy in (Policy(), None):
            recorded, standard = Kernel(siblings), Kernel(siblings)
            (r,), stats = collect_tree(recorded, task, policy, 'abcd' if policy else None, **budget)
            control = solve(standard, cfg, TARGET, policy, **budget, train=True)
            validate_record(r)
            self.assertEqual(recorded.calls, standard.calls)
            self.assertEqual(stats['trace'], control['stats']['trace'])
            self.assertEqual(r['buttons'], control['buttons'])
            self.assertEqual(r['price'], control['price'])
            self.assertEqual(r['steps'][0]['prior'], [.75, .25] if policy else [.5, .5])
            self.assertEqual(r['best']['price'], control['axes'][0]['price'])

    def test_planned_tasks_reject_hold_or_duplicate_names(self):
        tasks = [dict(TASK, name=str(i), config={'test': i}) for i in range(50)]
        hold = next(t['name'] for t in tasks if not int(digest(t['config'])[:8],16) % 10)
        allowed = next(t['name'] for t in tasks if int(digest(t['config'])[:8],16) % 10)
        with TemporaryDirectory() as tmp:
            p = Path(tmp) / 'plan.json'
            for names in ([hold], [allowed, allowed], ['missing']):
                p.write_text(json.dumps({'names': names}), encoding='utf-8')
                with self.assertRaises(ValueError):
                    _planned(tasks, p)
            p.write_text(json.dumps({'names': [allowed]}), encoding='utf-8')
            self.assertEqual(_planned(tasks, p)[0]['name'], allowed)

    def test_no_fabricated_labels_actions_or_visits(self):
        for mutate in (lambda r: r.pop('cold'), lambda r: r['cold']['rows'][0].update(at=0),
                       lambda r: r['price'].update(low=.5), lambda r: r['buttons'].pop(),
                       lambda r: r['steps'][0].update(visits=[1, 0]),
                       lambda r: r['steps'][0].update(chosen=1),
                       lambda r: r['steps'][0]['actions'].__setitem__(1, {'button': {'fake': 1}})):
            record = deepcopy(self.r)
            mutate(record)
            with self.assertRaises(ValueError):
                validate_record(record)
        validate_record(dict(self.r, cold=None, price=None))

    def test_encoding_keeps_raw_order_and_does_not_see_future_or_labels(self):
        r = self.r
        r['steps'][1].update(visits=[2, 0], pi=[1., 0.])
        validate_record(r)
        seen = []

        def encode(config, target, prefix, frame, actions, focus, **kwargs):
            seen.append((prefix, actions, kwargs))
            return digest(prefix)

        with patch.dict(sys.modules, encode=SimpleNamespace(encode=encode)):
            train = list(samples(r))
        self.assertEqual([s[0] for s in seen], [[], [A]])
        self.assertEqual(seen[1][1], [{'button': A}, {'button': B}])
        self.assertEqual(set(seen[0][2]), {'condition', 'budget'})
        self.assertTrue(all((p, av) == (1., 12) for _, _, p, av in train))
        self.assertIsNone(train[1][1])


if __name__ == '__main__':
    unittest.main()
