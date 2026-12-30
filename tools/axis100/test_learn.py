"""Train-only replay and audit tests: synthetic menus, no index, archive or model."""

import io
import json
import math
from pathlib import Path
from tempfile import TemporaryDirectory
from types import SimpleNamespace
import unittest
from unittest.mock import patch

import numpy as np

import encode
import learn
import records


def example(*, held=False, status='win', choice=1, tree=True):
    config = next({'task': i} for i in range(100) if (int(records.digest({'task': i})[:8], 16) % 10 == 0) == held)
    buttons = [{'step': {'anchor': {'window': 'Opening', 'turn': i}, 'command': 'Wait'}, 'binding': None}
               for i in range(3)]
    target = dict(alpha=.8, av=100, cycles=0)
    frame = dict(menus=[buttons], rows=[dict(status='menu', at=0, view=0)])
    step = dict(frame=frame, actions=[dict(button=b) for b in buttons], chosen=choice, focus=[],
                visits=[1, 2, 0] if tree else None, pi=[.25, .75, 0.] if tree else [.05, .9, .05],
                tested=[{}, {}, {}])
    cold = dict(points=[], rows=[dict(at=1, w=1., status=status, trail=[], turns=[0], av=75.)])
    return dict(name='held' if held else 'train', split='train', config=config, target=target, source='unit',
                condition=None, buttons=[buttons[choice]], steps=[step], cold=cold, price=records.price(cold, target, explain=False))


def encode_test(config, target, prefix, frame, actions, focus, **kwargs):
    return encode.Encoded(np.ones((2, encode.FEATURES), np.float32), np.zeros((len(actions), encode.FEATURES), np.float32))


class TrainingTest(unittest.TestCase):
    def setUp(self):
        tmp = TemporaryDirectory()
        self.addCleanup(tmp.cleanup)
        self.root = Path(tmp.name)
        self.manifest = {}
        self.encoder = patch.object(encode, 'encode', encode_test, create=True)
        self.encoder.start()
        self.addCleanup(self.encoder.stop)

    def write(self, *rows):
        for i, row in enumerate(rows):
            key = records.record_key(row)
            self.manifest[row['name']] = (key[0], key[3])
            records.write_record(self.root / 'raw' / f'{i}.json.gz', row)

    def prepare(self):
        return learn.prepare([self.root / 'raw'], self.root / 'shard', self.manifest)

    def load(self):
        return learn.load_shards([self.root / 'shard'], self.manifest)

    def test_prepare_leaves_full_menu_but_gradient_denominator_only_real_attempts(self):
        self.write(example(), example(status='budget', choice=0), example(held=True))
        summary = self.prepare()
        self.assertLess(summary['feature_bytes'], summary['counts']['feature_bytes_raw'])
        train, hold, counts, hashes = self.load()
        self.assertEqual((len(train), len(hold), len(hashes)), (2, 1, 1))
        self.assertFalse({s.config for s in train} & {s.config for s in hold})
        self.assertEqual(counts['train_tree_pi'], 2)
        self.assertEqual((counts['train_tested_actions'], counts['train_offered_actions']), (4, 6))
        self.assertEqual([(s.p, s.av) for s in train], [(1., 75.), (None, None)])
        self.assertEqual(train[0].pi, [.25, .75, None])
        self.assertEqual(len(train[0].x.actions), 3)
        self.assertFalse(train[0].x.actions.flags.writeable)
        del train, hold

    def test_repeated_axis_prefers_resolved_then_real_search_and_rejects_conflicts(self):
        self.write(example(status='budget'), example(tree=False), example(), example())
        self.prepare()
        train, hold, counts, _ = self.load()
        self.assertEqual((len(train), hold, train[0].ref), (1, [], (0, 2, 0)))
        self.assertEqual((counts['records'], counts['distinct_axes']), (4, 1))
        del train
        self.root.joinpath('shard').rename(self.root / 'old')
        records.write_record(self.root / 'raw' / 'new.json.gz', example(status='loss'))
        self.prepare()
        with self.assertRaisesRegex(ValueError, 'conflicting'):
            self.load()

    def test_alternate_manifest_cannot_admit_off_split_and_cold_bounds_must_intersect(self):
        self.write(example())
        self.prepare()
        extended = dict(self.manifest, other=('task2', 'target2'))
        with self.assertRaisesRegex(ValueError, 'stale'):
            learn.load_shards([self.root / 'shard'], extended)
        rows, *_ = learn.load_shards([self.root / 'shard'], extended, self.manifest)
        self.assertEqual(len(rows), 1)
        with self.assertRaisesRegex(ValueError, 'absent from train'):
            learn.load_shards([self.root / 'shard'], {'other': extended['other']}, self.manifest)
        del rows
        for bounds in ((.2, .7, 'unknown', None), (.1, 1., 'fail', None)):
            with self.assertRaisesRegex(ValueError, 'conflicting'):
                learn._intersect(bounds, (.8, .8, 'pass', 20))
        self.assertEqual(learn._intersect((.8, .8, 'pass', 10), (.5, .9, 'unknown', None)),
                         (.8, .8, 'pass', 10))

    def test_exploration_only_focus_is_not_a_value_update(self):
        r = example()
        point = dict(after=0, id={'kind': 'Crit'}, candidates=[dict(value='true', probability=1.)])
        pin = dict(after=0, id=point['id'], value='true')
        r['steps'][0]['focus'] = [pin]
        action = dict(actions=[dict(focus=pin)], visits=None, pi=None, focus=[], chosen=0,
                      frame=dict(points=[point], rows=[dict(status='budget', at=0, w=1.)]))
        r['steps'].insert(0, action)
        self.write(r)
        n = self.prepare()['counts']
        self.assertEqual((n['excluded_focus_av'], n['excluded_focus_p'], n['usable']), (1, 1, 1))
        train, *_ = self.load()
        self.assertEqual(train[0].ref, (0, 0, 1))
        self.assertEqual(learn.constants(train)['n_p'], 0)
        del train

    def test_reject_off_manifest_and_corrupt_or_stale_shards(self):
        self.write(example())
        with self.assertRaisesRegex(ValueError, 'absent from train'):
            learn.prepare([self.root / 'raw'], self.root / 'bad', {})
        self.prepare()
        with patch.object(encode, 'SCHEMA', -1), self.assertRaisesRegex(ValueError, 'stale'):
            self.load()
        with (self.root / 'shard' / 'index.jsonl').open('a') as f:
            f.write(' ')
        with self.assertRaisesRegex(ValueError, 'damaged'):
            self.load()
        with self.assertRaises(FileExistsError):
            self.prepare()

    def test_no_forced_policy_or_fake_winner(self):
        self.assertIsNone(learn._policy({'visits': [4, 0]}, [1., 0.], None))
        for step, label in [({'visits': None, 'tested': [{}, {}]}, None),
                            ({'visits': None, 'tested': [{}]}, 3.), ({'visits': [3, 0]}, None)]:
            with self.assertRaises(ValueError):
                learn._policy(step, [.5, .5], label)
        row = example(status='budget')
        row['steps'][0].update(visits=[0, 1, 0], pi=[0., 1., 0.])
        self.write(row)
        self.prepare()
        self.assertEqual(self.load()[:2], ([], []))
        with self.assertRaises(ValueError):
            learn.Replay([], 480)

    def test_audit_refs_and_masked_offpolicy_calibration(self):
        self.write(example(tree=False), example(held=True), example(status='loss', choice=0))
        self.prepare()
        train, hold, _, _ = self.load()
        policy = SimpleNamespace(steps=4, predict_batch=lambda samples: [([.1, .3, .6], .5, 70.) for x in samples])
        def update(rows, **kwargs):
            self.assertTrue(all(x is not hold[0].x for x, *_ in rows))
            self.assertEqual(len(rows), 2)
            policy.steps += 1
            return dict(policy=1., p=.3, av=.4, grad_norm=2., loss=1.175)
        policy.update = update
        args = learn.arguments(['--out', str(self.root / 'out'), '--shards', str(self.root / 'shard'), '--steps', '3'])
        log = io.StringIO()
        result = learn.optimize(args, policy, train, hold, log, {})
        self.assertEqual((result['start_step'], result['steps'], result['updates']), (4, 7, 3))
        n = result['draws']
        self.assertEqual((n['pi'], n['p'], n['av'], n['distill_pi'], n['tree_pi']), (6, 6, 3, 3, 3))
        updates = [e for e in map(json.loads, log.getvalue().splitlines()) if e['kind'] == 'update']
        self.assertEqual([e['step'] for e in updates], [5, 6, 7])
        for ref, target in zip(updates[0]['refs'], updates[0]['targets']):
            sample = next(s for s in train if list(s.ref) == ref)
            self.assertEqual(target, dict(pi=sample.pi, p=sample.p, av=sample.av))
        diag = result['hold']['after']
        self.assertEqual((diag['root_p_mse'], diag['root_av_mae'], diag['pi_top1']), (.25, 5., 1.))
        self.assertAlmostEqual(diag['pi_ce'], -.25 * math.log(.25) - .75 * math.log(.75))
        self.assertAlmostEqual(diag['uniform_ce'], math.log(2))
        self.assertEqual(result['constants'], dict(n_p=2, n_av=1, mean_p=.5, median_av=75.))
        self.assertEqual((diag['p_const_mse'], diag['av_const_mae']), (.25, 0.))
        del train, hold, sample

    def test_paired_menu_rounds_and_exposure_identity(self):
        rows = [learn.Sample((int(tree), i, 0), encode_test(None, None, None, None, [1, 2], []),
                             [.5, .5], None if tree else 1., None if tree else 60., 'Wait', tree, str((tree, i)))
                for tree in (False, True) for i in range(12)]
        a = learn.PairedReplay(rows[:12], 15, 'control')
        b = learn.PairedReplay(rows, 15, 'selfplay')
        cycles = []
        for _ in range(9):
            x, y = a.draw(8, 16), b.draw(8, 16)
            self.assertEqual([s.ref for s in x[4:]], [s.ref for s in y[4:]])
            self.assertEqual(len({s.config for s in x}), 8)
            self.assertEqual(sum(s.tree for s in y), 4)
            cycles.extend(s.ref for s in y[:4])
        self.assertTrue(all(len(set(cycles[i:i+12])) == 12 for i in range(0, 36, 12)))
        with self.assertRaisesRegex(ValueError, 'truncate'):
            a.draw(8, 15)

    def test_uniform_policy_never_enters_replay_or_quarantine(self):
        row = example()
        row['source'] = 'uniform_puct'
        self.write(row)
        with self.assertRaisesRegex(ValueError, 'uniform'):
            self.prepare()
        row.update(source='model_puct', model_sha256='a' * 64)
        self.root.joinpath('raw').rename(self.root / 'control')
        self.write(row)
        with self.assertRaisesRegex(ValueError, 'explicit matching'):
            learn.prepare([self.root/'raw'], self.root/'bad', self.manifest, 'b'*64)
        with patch.object(learn, '_QUARANTINE', {row['name']}):
            meta = learn.prepare([self.root/'raw'], self.root/'study', self.manifest, 'a'*64)
            self.assertEqual(meta['quarantine'], {'train': 1})
            rows, *_ = learn.load_shards([self.root/'study'], self.manifest, policy_sha256='a'*64)
            self.assertEqual(rows, [])

    def test_token_budget_seed_and_resume_integrity(self):
        self.write(example(), example(choice=0))
        self.prepare()
        train, *_ = self.load()
        for seed in range(10):
            draw = learn.Replay(train, seed).draw(16, 6)
            self.assertEqual({s.ref for s in draw}, {s.ref for s in train})
            self.assertEqual([s.ref for s in draw], [s.ref for s in learn.Replay(train, seed).draw(16, 6)])
            self.assertEqual(len(learn.Replay(train, seed).draw(16, 5)), 1)
        with self.assertRaisesRegex(ValueError, 'no truncation'):
            learn.optimize(SimpleNamespace(seed=1, tokens=2), None, train, [], None, {})
        self.assertAlmostEqual(learn.rate(100, 100, 1.), .2)
        self.assertEqual(learn.rate(1, 1, .2), .2)
        run = dict(schema=learn._schema(), manifest_sha256=records.digest(self.manifest), size='small')
        mock = SimpleNamespace(size='small', steps=7, save=lambda p, optimizer: p.write_bytes(b'adam'))
        meta = learn._checkpoint(mock, self.root, run)
        path = self.root / 'resume.pt'
        self.assertEqual(learn._resume(path, run), meta)
        path.write_bytes(b'changed')
        with self.assertRaisesRegex(ValueError, 'lineage'):
            learn._resume(path, run)
        del train, draw


if __name__ == '__main__':
    unittest.main()
