"""CPU-only checks on synthetic public observations; no simulator or saved weights."""

from copy import deepcopy
from io import BytesIO
import pickle
import unittest

import numpy as np

from model import Policy


def scene():
    anchor = {'actor': 'a', 'window': 'Primary', 'wave': 1, 'turn': 1}
    cast = {'Cast': {'actor': 'a', 'kind': 'Skill', 'skill_key': 's', 'targets': ['e']}}
    button = {'step': {'anchor': dict(anchor, source='Turn'), 'command': cast}, 'binding': None}
    event = {'kind': 'Crit', 'actor': 'a', 'target': 'e', 'path': [1]}
    pin = {'after': 0, 'id': event, 'value': 'true'}
    view = {'anchor': anchor, 'legal': [cast], 'units': [
        {'name': 'a', 'is_enemy': False, 'max_energy': 100, 'energy': 90},
        {'name': 'e', 'is_enemy': True, 'max_hp': 100, 'hp': 40}]}
    frame = {'views': [view], 'rows': [
        {'w': .3, 'status': 'menu', 'view': 0, 'trail': [[0, 0], [1, 0]]},
        {'w': .7, 'status': 'budget', 'view': None, 'trail': [[0, 1], [1, 1]]}],
        'points': [{'after': 0, 'id': dict(event, path=[i]),
                    'candidates': [{'value': 'true', 'probability': .3},
                                   {'value': 'false', 'probability': .7}]} for i in (1, 2)]}
    actions = [{'button': button}, {'focus': pin}, {'stop': True}]
    return {}, {'alpha': .8, 'av': 180, 'cycles': 0}, [], frame, actions, []


class ModelTests(unittest.TestCase):
    def setUp(self):
        self.policy = Policy(seed=480)
        self.args = scene()

    def test_one_distribution_for_all_worlds(self):
        probs, p, av = self.policy.predict(*self.args)
        self.assertAlmostEqual(sum(probs), 1., places=6)
        self.assertTrue(0 <= p <= 1 and 0 <= av < float('inf'))
        _, _, _, frame, actions, _ = self.args
        frame['rows'].reverse()
        actions.reverse()
        other, q, clock = self.policy.predict(*self.args)
        np.testing.assert_allclose([*probs, p, av], [*other[::-1], q, clock], atol=1e-6)
        # Split a row without changing its mass: the embedding must not depend on visit count.
        frame['rows'][1]['w'] = .1
        frame['rows'].append(dict(frame['rows'][1], w=.2))
        encoded = self.policy.encode(*self.args)
        np.testing.assert_allclose(encoded.mass, [.7, .3])
        self.assertEqual(self.policy.predict(*self.args), (other, q, clock))
        frame['rows'][0]['w'], frame['rows'][1]['w'] = .2, .6
        self.assertNotEqual(self.policy.predict(*self.args), (other, q, clock))

    def test_no_hidden_source_or_diagnostics(self):
        _, _, buttons, frame, actions, _ = self.args
        buttons.append(actions[0]['button'])
        before = self.policy.encode(*self.args)
        buttons[0]['step']['anchor']['source'] = {'Insert': 'not public'}
        frame['rows'][0]['detail'] = 'must not be learned'
        frame['stats'] = {'seed': 324}
        for a, b in zip(before, self.policy.encode(*self.args)):
            np.testing.assert_array_equal(a, b)

    def test_public_draw_identity_history_and_binding(self):
        _, goal, buttons, frame, actions, focus = self.args
        pin = actions[1]['focus']
        actions.append({'focus': dict(pin, id=frame['points'][1]['id'])})
        before = self.policy.encode(*self.args)
        self.assertFalse(np.array_equal(before.actions[1], before.actions[-1]))
        # Draw probabilities and retained mass are decision features, not labels.
        np.testing.assert_allclose(before.actions[1, -4:], [.3, .3, .3, 0])
        confirm = deepcopy(actions[0]['button'])
        confirm['binding'] = confirm['step']['command']
        confirm['step']['command'] = 'Confirm'
        buttons.append(confirm)
        changed = self.policy.encode(*self.args)
        self.assertFalse(np.array_equal(before.goal, changed.goal))
        buttons[0]['binding']['Cast']['targets'] = ['a']
        self.assertFalse(np.array_equal(changed.goal, self.policy.encode(*self.args).goal))
        rebound = self.policy.encode(*self.args)
        focus.append(pin)
        with_focus = self.policy.encode(*self.args)
        self.assertFalse(np.array_equal(rebound.goal, with_focus.goal))
        goal['av'] = 56
        self.assertFalse(np.array_equal(with_focus.goal, self.policy.encode(*self.args).goal))

    def test_masked_values_and_ragged_policy_targets(self):
        full = self.policy.encode(*self.args)
        singleton = full._replace(actions=full.actions[1:2])
        batch = [(full, [.1, .8, .1], None, None), (singleton, [1.], None, None)]
        result = self.policy.update(pickle.loads(pickle.dumps(batch)))
        self.assertGreater(result['policy'], 0)
        self.assertEqual((result['p'], result['av']), (0., 0.))
        self.assertNotIn('p', self.policy.moments)
        self.assertNotIn('av', self.policy.moments)
        for pi in ([.5, .5], [.1, .1, .1], [-1., 0., 2.]):
            with self.assertRaises(ValueError):
                self.policy.update([(full, pi, None, None)])
        for p, av in ((1.1, None), (float('nan'), 50.), (1., -1.), (None, float('inf'))):
            with self.assertRaises(ValueError):
                self.policy.update([(singleton, [1.], p, av)])

    def test_mixed_mask_gradient_matches_finite_difference(self):
        model = self.policy
        sample = model.encode(*self.args)
        one = sample._replace(actions=sample.actions[:1])
        batch = [(sample, [.1, .8, .1], .75, None), (one, [1.], None, 42.)]
        model.params = {k: w.astype(np.float64) for k, w in model.params.items()}
        _, gradients = model._loss_and_grad(batch)
        for name, weights in model.params.items():
            grad = gradients[name]
            i = np.unravel_index(np.argmax(abs(grad)), weights.shape)
            old = weights[i]
            weights[i] = old + 1e-5
            plus = model._loss_and_grad(batch)[0]['loss']
            weights[i] = old - 1e-5
            minus = model._loss_and_grad(batch)[0]['loss']
            weights[i] = old
            self.assertAlmostEqual((plus - minus) / 2e-5, grad[i], places=6, msg=name)

    def test_reject_invalid_npz(self):
        for extra in ({'version': 2}, {'p': np.zeros(1, dtype=np.float32)},
                      {'av': np.full_like(self.policy.params['av'], np.nan)}, {'step_p': 1}):
            checkpoint = BytesIO()
            np.savez(checkpoint, **(dict(self.policy.params, version=1) | extra))
            with self.assertRaises(ValueError):
                Policy.load(BytesIO(checkpoint.getvalue()), resume=True)
        for data in (b'', b'PK\x03\x04truncated'):
            with self.assertRaises(ValueError):
                Policy.load(BytesIO(data))

    def test_three_heads_learn_and_resume(self):
        sample = self.policy.encode(*self.args)
        batch = [(sample, [0., 1., 0.], .8, 48.)]
        for _ in range(45):
            self.policy.update(batch)
        probs, p, av = self.policy.predict(*self.args)
        self.assertGreater(probs[1], .95)
        self.assertAlmostEqual(p, .8, delta=.08)
        self.assertAlmostEqual(av, 48., delta=5.)
        state = BytesIO()
        self.policy.save(state)
        resumed = Policy.load(BytesIO(state.getvalue()), resume=True)
        self.assertEqual(resumed.update(batch), self.policy.update(batch))
        expected = self.policy.predict(*self.args)
        self.assertEqual(resumed.predict(*self.args), expected)
        weights = BytesIO()
        self.policy.save(weights, optimizer=False)
        weights.seek(0)
        inference = Policy.load(weights)
        self.assertFalse(inference.moments)
        self.assertEqual(inference.predict(*self.args), expected)


if __name__ == '__main__':
    unittest.main()
