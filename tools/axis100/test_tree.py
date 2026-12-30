"""Bound-input tree regressions. No weights, account data or simulator required."""

import unittest

import bridge
from records import digest, labels, validate_record
from test_search import A, B, DRAW, Kernel, TARGET, button, frame
from tree import solve


class Policy:
    def __init__(self, preferred=None, value=None):
        self.preferred = preferred
        self.value = value or (lambda buttons: (.9, 5))
        self.calls = []
        self.inputs = []

    def encode(self, config, target, buttons, frame, actions, focus, **kwargs):
        self.inputs.append((buttons, actions, focus, kwargs))
        return buttons, actions

    def predict_batch(self, samples):
        self.calls.append(len(samples))
        return [([10 if a == self.preferred else 1 for a in actions], *self.value(buttons))
                for buttons, actions in samples]


def validate(report):
    validate_record(dict(report, split='train', source='synthetic', name='synthetic'))


class TreeTests(unittest.TestCase):
    def test_bare_never_completes_or_verifies_a_sibling(self):
        kernel = Kernel(lambda b, cap, f: frame([A, B], at=len(b)) if b != [A] else frame(5, at=1))
        net = Policy({'button': B})
        out = solve(kernel, {}, TARGET, net, simulations=0, train=True, depth=2)
        validate(out)
        self.assertEqual([b for b, *_ in kernel.calls], [[], [B], [B, B]])
        self.assertEqual(out['axes'], [])
        self.assertIsNone(out['cold'])
        self.assertIsNone(out['price'])
        self.assertEqual(out['stats']['selected_buttons_sha256'], digest([B, B]))
        self.assertTrue(out['stats']['truncated'])
        self.assertEqual(out['stats']['simulations_run'], 0)
        self.assertTrue(all(t['chosen'] == t['argmax'] and t['pi'] is t['visits'] is None
                            for t in out['stats']['trace']))
        self.assertEqual(net.calls, [1, 1])

    def test_bare_focus_before_entry_charges_every_unlocked_history(self):
        def evaluate(buttons, cap, pins):
            a, b = (7, 14) if buttons else ([A], [A])
            return frame(a, 'off_focus' if pins else b, at=len(buttons))

        pin = dict(after=0, id=DRAW, value='true')
        condition = {'if': dict(after=0, id=DRAW, values=['true'])}
        net = Policy({'focus': pin})
        kernel = Kernel(evaluate)
        out = solve(kernel, {}, TARGET, net, simulations=0, condition=condition, train=True)
        validate(out)
        self.assertEqual([f for _, _, f, _ in kernel.calls], [[], [pin], [pin], []])
        self.assertEqual(out['stats']['focus_chosen'], 1)
        self.assertEqual(out['stats']['focus_rejected'], 1)
        self.assertEqual(out['axes'][0]['prediction'], {'p': .9, 'av': 5})
        self.assertEqual(out['price']['natural'], [1, 1])
        self.assertEqual(labels(out), (.6, None))
        self.assertEqual(net.inputs[0][-1], dict(condition=condition, budget=out['budget']))
        self.assertEqual(net.inputs[-1][2], [pin])

    def test_bare_model_can_stop_even_with_a_menu(self):
        kernel = Kernel(lambda b, cap, f: frame(4, [B], at=1) if b else frame([A]))
        out = solve(kernel, {}, dict(TARGET, alpha=.5), Policy({'stop': True}), simulations=0,
                    train=True, focus_limit=0)
        validate(out)
        self.assertEqual([b for b, *_ in kernel.calls], [[], [A], [A]])
        self.assertEqual(out['stats']['trace'][-1]['action'], {'stop': True})
        self.assertEqual(labels(out), (.6, 4))

    def test_no_per_world_choice_and_no_collapsing_binding_or_source(self):
        c = button('C', {'Confirm': {'step': 1, 'press': 2}})

        def evaluate(buttons, cap, focus):
            if not buttons:
                return frame([A, dict(reversed(A.items()))], [B, c])
            if buttons == [A]:
                return frame(10, 'illegal', at=1)
            return frame('illegal', 9, at=1)

        out = solve(Kernel(evaluate), {}, TARGET, None, focus_limit=0, simulations=24)
        self.assertEqual(out['stats']['root_actions'], 3)
        self.assertEqual(out['stats']['verified'], 3)
        self.assertEqual([a['price']['low'] for a in out['axes']], [.6, .4, .4])
        self.assertTrue(all(a['price']['status'] == 'fail' for a in out['axes']))
        self.assertEqual(out['stats']['model_calls'], 0)

    def test_batched_frontier_real_visits_and_no_unvisited_policy_mass(self):
        buttons = [button(f'B{i}') for i in range(6)]

        def evaluate(b, cap, focus):
            if not b:
                return frame(buttons)
            if len(b) == 1:
                return frame([A, B], at=1)
            return frame(8 if b[-1] == A else 6, at=2)

        net = Policy()
        out = solve(Kernel(evaluate), {}, TARGET, net, simulations=4, batch_size=4, train=True)
        validate(out)
        first = out['steps'][0]
        self.assertEqual(net.calls, [1, 4])
        self.assertEqual(out['stats']['model_samples'], 5)
        self.assertEqual(out['stats']['max_batch'], 4)
        self.assertEqual(sorted(first['visits']), [0, 0, 1, 1, 1, 1])
        self.assertEqual(len(first['actions']), 6)
        self.assertTrue(all(n or not p for n, p in zip(first['visits'], first['pi'])))
        self.assertEqual(len(out['axes']), 2)
        self.assertEqual(labels(out), (1., 6))
        self.assertEqual(out['stats']['verified'], 2)
        self.assertEqual(out['stats']['simulations_run'], 6)

    def test_model_value_selects_a_different_winning_prefix_than_argmax(self):
        def evaluate(b, cap, focus):
            if len(b) < 2:
                return frame([A] if b else [A, B], at=len(b))
            return frame(9 if b[0] == B else 'loss', at=2)

        policy = Policy({'button': A}, lambda b: (.9 if b == [B] else .1, 8))
        bare = solve(Kernel(evaluate), {}, TARGET, policy, simulations=0)
        tree = solve(Kernel(evaluate), {}, TARGET, policy, simulations=2)
        self.assertEqual(bare['axes'][0]['price']['status'], 'fail')
        self.assertEqual(tree['axes'][0]['buttons'], [B, A])
        self.assertEqual(tree['axes'][0]['price']['status'], 'pass')
        self.assertIsNone(tree['axes'][0]['prediction'])
        self.assertNotEqual(tree['stats']['trace'][0]['argmax'], tree['stats']['trace'][0]['chosen'])

    def test_checked_stop_and_later_axes_are_priced_with_the_original_condition(self):
        kernel = Kernel(lambda b, cap, f: [frame([A]), frame(7, [B], at=1), frame('early', 9, at=2)][len(b)])
        condition = {'must': {'after': 0, 'id': DRAW, 'values': ['true']}}
        out = solve(kernel, {}, dict(TARGET, alpha=.5), Policy(), train=True,
                    condition=condition, focus_limit=0, simulations=12)
        validate(out)
        self.assertEqual([a['buttons'] for a in out['axes']], [[A], [A, B]])
        self.assertEqual([a['price']['low'] for a in out['axes']], [.6, 0])
        self.assertEqual(labels(out), (.6, 7))
        self.assertEqual([b for b, _, _, cold in kernel.calls if cold], [[A], [A, B]])

    def test_cold_only_unknown_does_not_train_even_if_pass(self):
        kernel = Kernel(lambda b, cap, f: frame(8, 'unknown', at=1) if b else frame([A]))
        out = solve(kernel, {}, dict(TARGET, alpha=.5), Policy(), train=True, focus_limit=0)
        validate(out)
        self.assertEqual(out['price']['status'], 'pass')
        self.assertEqual(labels(out), (None, None))

    def test_zero_and_exhausted_cap_retry_bounds(self):
        for cap, verify, expected in [(2, 32, [2, 4, 8, 32]), (8, 3, [8, 3]), (0, 8, [0, 8])]:
            kernel = Kernel(lambda b, n, f: frame('budget'))
            out = solve(kernel, {}, TARGET, None, cap=cap, verify_cap=verify, simulations=0)
            self.assertEqual([c[1] for c in kernel.calls], expected)
            self.assertEqual(out['stats']['retries'], len(expected) - 2)
            self.assertEqual(out['axes'][0]['price']['status'], 'unknown')

    def test_invalid_target_budget_prediction_and_condition_rejected(self):
        k = Kernel(lambda b, n, f: frame([A, B]))
        for kwargs in (dict(top=0), dict(batch_size=0), dict(depth=True), dict(condition={'or': []})):
            with self.assertRaises(ValueError):
                solve(k, {}, TARGET, None, **kwargs)
        for bad in (dict(alpha=True), dict(av=-1), dict(cycles=2**64)):
            with self.assertRaises(ValueError):
                solve(k, {}, dict(TARGET, **bad), None)
        with self.assertRaises(ValueError):
            solve(k, {}, TARGET, Policy(value=lambda b: (1.2, 3)))


if __name__ == '__main__':
    unittest.main()
