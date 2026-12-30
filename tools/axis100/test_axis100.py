"""Model CLI contract without torch, simulator data or old solutions."""

import json
import os
from pathlib import Path
import tempfile
import unittest
from unittest.mock import patch

import axis100
import axis


class FakePolicy:
    size, device, n_params, steps = 'test', 'cpu', 2, 1

    def encode(self, config, target, buttons, frame, actions, focus, *, condition, budget):
        self.condition, self.budget = condition, budget
        return actions

    def predict_batch(self, samples):
        return [([1 / len(actions)] * len(actions), .9, 71.) for actions in samples]


class Kernel:
    def __init__(self, **kwargs):
        pass

    def __enter__(self):
        return self

    def __exit__(self, *args):
        pass

    def load(self, config):
        self.config = config

    def probe(self, buttons, *, cold=False, focus=(), **kwargs):
        if cold and focus:
            raise AssertionError('cold lock')
        menus = []
        for i in (1, 2):
            anchor = dict(wave=1, turn=1, actor='UID_1101', spawn=1, action=i, window='Primary', occurrence=0,
                          source='Turn')
            menus.append(dict(step=dict(anchor=anchor, command='Wait'), binding=None))
        status = 'win' if buttons else 'menu'
        row = dict(avatar_deaths=[], status=status, trail=[], at=len(buttons), view=0, av=70, turns=[0], w=1.)
        return dict(points=[], rows=[row], views=[{}], menus=[menus], stats={},
                    windows=[dict(min_av=50, max_av=50)] * len(buttons))


class TestCLI(unittest.TestCase):
    def setUp(self):
        tmp = tempfile.TemporaryDirectory()
        self.addCleanup(tmp.cleanup)
        self.folder = Path(tmp.name)
        self.config = self.folder / 'game.json'
        self.config.write_text('{}', encoding='utf-8')
        self.model = self.folder / 'model.pt'
        self.model.write_bytes(b'test')
        event = dict(kind='Crit', wave=1, turn=1, attack=1, actor='A', spawn=1, ability='a', path=[1],
                     target='B', target_spawn=1, occurrence=0)
        self.condition = {'not': {'must': {'after': 0, 'id': event, 'values': ['true']}}}
        path = self.folder / 'condition.json'
        path.write_text(json.dumps(self.condition), encoding='utf-8')
        self.args = axis100.parser().parse_args(['search', str(self.config), '--model', str(self.model),
            '--condition', str(path), '--data', str(self.folder), '--out', str(self.folder / 'out'), '--top', '2'])

    def test_multiple_axes_read_by_v0(self):
        policy = FakePolicy()
        with patch.dict(os.environ), patch.object(axis100, 'Kernel', Kernel), patch.object(axis100, 'load_policy', return_value=policy):
            axis100.run(self.args)
            self.assertEqual(os.environ['HSR_AXIS_DATA'], str(self.folder.resolve()))
        self.assertEqual(policy.condition, self.condition)
        self.assertEqual(policy.budget['cap'], 12)
        path = self.args.out / 'report.json'
        report = axis.read_json(path)
        old_args = axis.parser().parse_args(['verify', str(path), '--cap', '128', '--out', str(self.folder / 'verify')])
        replayed = axis.verify(old_args, Kernel())
        self.assertEqual(len(report['axes']), 2)
        self.assertEqual(replayed['condition'], self.condition)
        for original, copy in zip(report['axes'], replayed['axes'], strict=True):
            for key in ('buttons', 'windows', 'price'):
                self.assertEqual(original[key], copy[key])
        md = (self.args.out / 'report.md').read_text(encoding='utf-8')
        self.assertIn('等待（Wait）', md)
        self.assertNotIn('不编码该条件', md)
        with self.assertRaises(FileExistsError):
            axis100.run(self.args)

    def test_refuses_invalid_public_view_even_after_the_last_action(self):
        class BadKernel(Kernel):
            def probe(self, *args, **kwargs):
                frame = super().probe(*args, **kwargs)
                if kwargs.get('cold'):
                    frame['views'] = [{'units': [{'max_hp': -1}]}]
                return frame

        with patch.dict(os.environ), patch.object(axis100, 'Kernel', BadKernel), \
                patch.object(axis100, 'load_policy', return_value=FakePolicy()):
            with self.assertRaisesRegex(ValueError, 'invalid_view'):
                axis100.run(self.args)
        self.assertFalse(self.args.out.exists())

    def test_rejects_conditions_and_invalid_budgets_before_model_or_index(self):
        self.args.top = 0
        with self.assertRaises(ValueError):
            axis100.run(self.args)
        self.args.top = 1
        self.args.condition.write_text('null', encoding='utf-8')
        with self.assertRaisesRegex(ValueError, 'null'):
            axis100.run(self.args)
        self.args.condition.write_text('{"must":{},"must":{}}', encoding='utf-8')
        with self.assertRaisesRegex(ValueError, '重复'):
            axis100.run(self.args)
        self.assertFalse(self.args.out.exists())


if __name__ == '__main__':
    unittest.main()
