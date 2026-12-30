"""No simulator, weights, torch, account data, or recorded button strings."""

from copy import deepcopy
import unittest

import numpy as np

from encode import Encoded, FEATURES, InvalidView, MASS, batch, encode, invalid_view
from pricing import price


TARGET = dict(alpha=.8, av=180, cycles=0)
ANCHOR = dict(actor='A', wave=1, turn=3, spawn=1, action=3, window='Primary', occurrence=4)
DRAW = dict(kind='Crit', actor='A', wave=1, turn=1, spawn=1, attack=2,
            ability='draw', target='E', target_spawn=3, occurrence=0, path=[0])


def button(targets=('E',), command=None):
    cast = dict(Cast=dict(actor='A', kind='Skill', skill_key='Skill02', targets=list(targets)))
    return dict(step=dict(anchor=dict(ANCHOR, source='Turn'), command=command or cast),
                binding=cast if command == 'Confirm' else None)


def view(hp=10):
    return dict(anchor=dict(ANCHOR), legal=[button()['step']['command'], 'Wait'], bp=3, av=20, units=[
        dict(name='A', is_enemy=False, energy=90, max_energy=100, hp=100, max_hp=100),
        dict(name='E', is_enemy=True, hp=hp, max_hp=100, toughness=60, max_toughness=90),
        dict(name='F', is_enemy=True, hp=10, max_hp=100, markers=[dict(status_id=30020010, layer=1)])])


def menu(*weights):
    return dict(views=[view(10 + i * 10) for i in range(len(weights))], points=[],
                rows=[dict(w=w, at=0, status='menu', view=i) for i, w in enumerate(weights)])


def sample(frame, choices=None, buttons=(), focus=(), **kwargs):
    if choices is None:
        choices = [dict(button=button()), dict(button=button(command='Wait')), dict(stop=True)]
    return encode({}, TARGET, buttons, frame, choices, focus, **kwargs)


def dist(event, yes, no):
    return dict(after=0, id=event, candidates=[dict(value='true', probability=yes),
                                             dict(value='false', probability=no)])


class EncodeTests(unittest.TestCase):
    def test_padding_lengths_and_bad_inputs(self):
        a = sample(menu(1.))
        b = sample(menu(.8, .2), [dict(stop=True)])
        data = batch([a, b])
        self.assertEqual(data['tokens'].shape, (2, len(b.tokens), FEATURES))
        self.assertEqual(data['action_mask'].tolist(), [[True, True, True], [True, False, False]])
        np.testing.assert_array_equal(data['tokens'][0, :len(a.tokens)], a.tokens)
        self.assertFalse(data['token_mask'][0, len(a.tokens):].any())
        self.assertFalse(data['tokens'][0, len(a.tokens):].any())
        self.assertEqual(data['tokens'].dtype, np.float32)
        for bad in ([], [a._replace(tokens=a.tokens[:, :-1])], [a._replace(actions=a.actions[:0])],
                    [Encoded(a.tokens * np.nan, a.actions)], [Encoded(-a.tokens, a.actions)]):
            with self.assertRaises(ValueError):
                batch(bad)
        for bad in (menu(), menu(.7), menu(-.2, 1.2)):
            with self.assertRaises(ValueError):
                sample(bad)

    def test_negative_public_hp_cap_is_not_a_zero_cap_or_a_losing_world(self):
        # train-0507: one selectable summon reported hp=1 but a negative max_hp.
        f = menu(.3, .2, .15, .13, .1, .07, .05)
        enemy = f['views'][-1]['units'][1]
        enemy.update(hp=1., max_hp=0.)
        self.assertFalse(invalid_view(f))
        self.assertTrue(np.isfinite(sample(f).tokens).all())
        for value in (-195158256186.75702, -.01):
            enemy['max_hp'] = value
            original = deepcopy(f)
            self.assertTrue(invalid_view(f))
            with self.assertRaisesRegex(InvalidView, 'negative max_hp'):
                sample(f)
            self.assertEqual(f, original)

    def test_no_hidden_source_future_or_diagnostics(self):
        frame, b = menu(1.), button()
        opts = [dict(button=b), dict(stop=True)]
        s = sample(frame, opts, [b])
        b['step']['anchor']['source'] = {'Insert': {'private': 'site'}}
        frame.update(stats={'seed': 909}, windows=[{'max_av': 1e5}], menus=[['private']])
        frame['rows'][0]['detail'] = 'internal error'
        frame['views'][0].update(prefix=[b], hidden={'future': 1})
        frame['views'][0]['units'][0]['private'] = 42
        t = sample(frame, opts, [b], budget=dict(seed=42, selected=100, kernel_seconds=8))
        np.testing.assert_array_equal(s.tokens, t.tokens)
        np.testing.assert_array_equal(s.actions, t.actions)
        frame['points'] = [dict(dist(DRAW, .5, .5), after=2)]
        with self.assertRaisesRegex(ValueError, 'beyond'):
            sample(frame, opts, [b])

    def test_independent_menu_and_public_ordered_bindings(self):
        f = menu(1.)
        options = [dict(button=button(targets, command))
                   for command in ('Confirm', None) for targets in (('E', 'F'), ('F', 'E'), ('E', 'F', 'E'))]
        options.extend([dict(button=button(command='Wait')), dict(stop=True)])
        a = sample(f, options)
        self.assertEqual(len(set(map(bytes, a.actions))), len(options))
        b = sample(f, options[4:1:-1])
        np.testing.assert_array_equal(b.tokens, a.tokens)
        np.testing.assert_array_equal(b.actions, a.actions[4:1:-1])
        options[0]['button']['step']['anchor']['occurrence'] += 1
        self.assertFalse(np.array_equal(a.actions[0], sample(f, options).actions[0]))
        s = sample(f, buttons=[options[0]['button'], options[1]['button']])
        t = sample(f, buttons=[options[1]['button'], options[0]['button']])
        self.assertFalse(np.array_equal(s.tokens, t.tokens))
        np.testing.assert_array_equal(s.actions, t.actions)

    def test_same_observation_after_mass_split_and_row_permutation(self):
        f = menu(.7, .3)
        s = sample(f)
        f['views'].append(deepcopy(f['views'][0]))
        f['rows'][0]['w'] = .2
        f['rows'].append(dict(f['rows'][0], w=.5, view=2))
        f['rows'].reverse()
        t = sample(f)
        np.testing.assert_array_equal(s.tokens, t.tokens)
        np.testing.assert_array_equal(s.actions, t.actions)
        np.testing.assert_allclose(s.tokens[:, MASS], [1, *([.7] * 4), *([.3] * 4)])
        # Two actual enemy HP observations, not a mass-averaged third one.
        np.testing.assert_allclose(s.tokens[[3, 7], 114], [.1, .2])
        f['views'][1]['legal'] = ['Wait']
        np.testing.assert_allclose(sample(f).actions[:2, 130], [.7, 1.])

    def test_tail_mass_and_candidate_offered_only_in_tail(self):
        f = menu(.3, .2, .15, .13, .1, .07, .04, .01)
        for v in f['views'][:-1]:
            v['legal'] = ['Wait']
        s = sample(f)
        self.assertEqual(len(s.tokens), 1 + 6 * 4)
        np.testing.assert_allclose(s.tokens[0, 59:61], [.05, 1])
        for start in (64, 72, 80):
            self.assertAlmostEqual(s.tokens[0, start:start + 8].sum(), .05)
        np.testing.assert_allclose(s.actions[:2, 130], [.01, 1.])
        self.assertEqual(s.actions[0, 10:16].sum(), 0)

    def test_draw_id_conditional_odds_absence_and_cutoff(self):
        a, b = DRAW, dict(DRAW, path=[1])
        f = menu(.0625, .1875, .25, .25, .125, .125)
        root = dist(dict(a, kind='RandomConfig'), 2, 4)
        root['candidates'].extend([dict(value='skip', probability=1), dict(value='cut', probability=1)])
        f['points'] = [root, dist(b, 1, 3), dist(b, 2, 2)]
        trails = [[[0, 0], [1, 0]], [[0, 0], [1, 1]], [[0, 1], [2, 0]],
                  [[0, 1], [2, 1]], [[0, 2]], [[0, 3]]]
        for row, trail in zip(f['rows'], trails):
            row['trail'] = trail
        f['rows'][-1].update(status='budget', view=None)
        pin = dict(after=0, id=b, value='true')
        choices = [dict(focus=pin), dict(focus=dict(pin, id=root['id'])), dict(focus=dict(pin, value='false'))]
        s = sample(f, choices)
        np.testing.assert_allclose(s.actions[0, 112:117], [.25, .5, .3125, .125, .125])
        self.assertEqual(len(set(map(bytes, s.actions))), 3)
        base = dict(after=0, id=b, values=['true'])
        must = sample(f, choices, condition={'must': base})
        optional = sample(f, choices, condition={'if': base})
        self.assertEqual(price(f, TARGET, {'must': base})['evidence'], [.3125, .4375])
        np.testing.assert_allclose(must.tokens[0, 56:59], [.3125, .5625, .125])
        np.testing.assert_allclose(optional.tokens[0, 56:59], [.4375, .4375, .125])
        full = {'or': [{'must': base}, {'and': [{'not': {'if': base}}, {'must': base}]}]}
        expr = sample(f, choices, focus=[pin], condition=full)
        np.testing.assert_allclose(expr.tokens[0, 56:59], must.tokens[0, 56:59])
        self.assertEqual(len(expr.tokens) - len(s.tokens), 7)
        self.assertEqual(expr.tokens[:, 5].sum(), 1)
        self.assertEqual(expr.tokens[:, 6].sum(), 6)
        with self.assertRaises(ValueError):
            sample(f, condition={'or': []})

    def test_extreme_mass_and_public_budget_target_fields(self):
        f = menu(1., 0., 1e-200)
        f['rows'][1].update(status='off_focus', view=None)
        other = dict(DRAW, path=[1])
        f['points'] = [dist(DRAW, 1e-200, 1), dist(other, 1e-200, 1)]
        f['rows'][1]['trail'] = [[0, 0], [1, 0]]
        f['rows'][2]['trail'] = [[0, 0], [1, 1]]
        f['rows'][0]['trail'] = [[0, 1]]
        choices = [dict(focus=dict(after=0, id=other, value='true')),
                   dict(focus=dict(after=0, id=DRAW, value='true'))]
        self.assertTrue(price(f, TARGET)['has_unknown'])
        s = sample(f, choices)
        self.assertEqual(s.tokens[0, 55], 1)  # positive support even after f64 underflow
        np.testing.assert_allclose(s.actions[0, 118:121], [1, 1, 1])
        for key in ('alpha', 'av', 'cycles'):
            goal = dict(TARGET, **{key: 1})
            other = encode({}, goal, [], f, choices)
            self.assertFalse(np.array_equal(other.tokens, s.tokens))
        for key in ('cap', 'depth', 'verify_cap', 'focus_limit', 'simulations'):
            other = sample(f, choices, budget={key: 8})
            self.assertFalse(np.array_equal(other.tokens, s.tokens))
        self.assertNotEqual(s.actions[0, 109], s.actions[1, 109])


if __name__ == '__main__':
    unittest.main()
