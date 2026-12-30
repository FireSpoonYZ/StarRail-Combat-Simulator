"""The extra episode never substitutes an action in the independent greedy trajectory."""

import unittest

import bridge
import guided
from records import digest
from test_search import A, B, DRAW, Kernel, TARGET, button, frame
from test_tree import Policy
import tree


def edge(score, index, last, opening=A):
    buttons = [opening, last]
    return score, -index, guided._state(buttons, []), buttons, [], index, {'button': last}, 1., .5


class GuidedTests(unittest.TestCase):
    def test_soft_diversity_keeps_top_priority_and_can_explore_a_different_family(self):
        wait = {'step': {'command': 'Wait'}, 'binding': None}
        other = {'step': {'command': {'Cast': {'kind': 'Ultimate'}}}, 'binding': None}
        first = edge(0., 0, wait)
        same = edge(-.1, 1, wait, B)
        different = edge(-2., 2, other, B)
        self.assertEqual(guided._diverse([different, same, first], 2, set()), [first, different])
        unlikely = edge(-9., 3, other, B)
        self.assertEqual(guided._diverse([unlikely, same, first], 2, set()), [first, same])

    def test_only_visible_binding_and_targets_distinguish_commands(self):
        first = edge(0., 0, A)
        alternate_site = edge(-.1, 1, button('B', {'Confirm': {'press': 4}}))
        target = edge(-1., 2, B)
        self.assertEqual(guided._groups(first)[-1], guided._groups(alternate_site)[-1])
        self.assertNotEqual(first[2], alternate_site[2])
        self.assertEqual(guided._diverse([first, alternate_site, target], 2, set()), [first, target])
        self.assertEqual(guided._diverse([first, alternate_site, target], 2, {first[2]}),
                         [alternate_site, target])

    def test_different_event_paths_do_not_share_pin_identity(self):
        def groups(path):
            pin = dict(after=0, id=dict(DRAW, path=path), value='true')
            e = 0., 0., guided._state([], [pin]), [], [pin], 0, {'focus': pin}, 1., .5
            return guided._groups(e)

        a, b = groups([1]), groups([2])
        self.assertEqual(a[:-1], b[:-1])
        self.assertNotEqual(a[-1], b[-1])

    def test_unmodified_bare_rollout_precedes_every_other_probe(self):
        def evaluate(buttons, cap, pins):
            if not buttons:
                return frame([A, B])
            return frame(12 if buttons == [A] else 6, at=1)

        net = Policy({'button': A})
        solo_kernel, kernel = Kernel(evaluate), Kernel(evaluate)
        solo = tree.solve(solo_kernel, {}, TARGET, net, simulations=0, cap=12, depth=32, seed=480, verify_cap=128)
        out = guided.solve(kernel, {}, TARGET, net)
        stats = out['stats']
        self.assertEqual(stats['trace'], solo['stats']['trace'])
        self.assertEqual(stats['selected'], solo['stats']['selected'])
        self.assertEqual(kernel.calls[:stats['bare_probes']], solo_kernel.calls)
        self.assertEqual([a['buttons'] for a in out['axes']], [[B], [A]])
        self.assertTrue(all(a['prediction'] is None for a in out['axes']))
        self.assertEqual(stats['selected']['buttons_sha256'], digest([A]))
        self.assertEqual(stats['probes'], len(kernel.calls))
        self.assertEqual(stats['guided_probes'], len(kernel.calls)-len(solo_kernel.calls))
        self.assertEqual(net.inputs[0][-1]['budget']['simulations'], 0)
        self.assertEqual(net.inputs[-1][-1]['budget']['simulations'], 4)
        self.assertEqual([b for b, _, _, cold in kernel.calls if cold], [[A], [B]])

    def test_zero_simulations_never_branches_and_training_is_rejected(self):
        k = Kernel(lambda b, c, f: frame('loss', at=1) if b else frame([A, B]))
        out = guided.solve(k, {}, TARGET, Policy({'button': A}), simulations=0)
        self.assertEqual([b for b, *_ in k.calls], [[], [A], [A]])
        self.assertEqual(out['axes'][0]['prediction'], {'p': .9, 'av': 5})
        with self.assertRaises(ValueError):
            guided.solve(k, {}, TARGET, None, train=True)
        with self.assertRaises(ValueError):
            guided.solve(k, {}, TARGET, None, simulations=-1)

    def test_exact_stop_rejection_does_not_prune_a_live_sibling_or_extension(self):
        condition = {'must': dict(after=0, id=DRAW, values=['false'])}

        def evaluate(b, c, f):
            if not b:
                return frame([A, B])
            if b == [A]:
                return frame('unknown', at=1)
            if b == [B]:
                return frame(5, [A], at=1)
            return frame('early', 9, at=2)

        k = Kernel(evaluate)
        out = guided.solve(k, {}, dict(TARGET, alpha=.35), Policy({'button': A}), condition=condition,
                           focus_limit=0, simulations=2, depth=2)
        self.assertEqual([b for b, _, _, cold in k.calls if cold], [[A], [B, A]])
        self.assertEqual(out['stats']['skipped_stops'], 1)
        self.assertEqual(out['condition'], condition)
        self.assertEqual(out['axes'][0]['price']['low'], .4)
        self.assertEqual(out['stats']['selected']['status'], 'fail')

    def test_retain_speculative_high_bound_even_at_zero_observed_win(self):
        c = button('other')

        def evaluate(b, cap, f):
            if not b:
                return frame([A, B, c])
            if b == [A]:
                return frame('loss', at=1)
            if b == [B]:
                return frame('budget' if cap < 128 else 8, at=1)
            return frame(9, 'budget' if cap < 128 else 'loss', at=1)

        k = Kernel(evaluate)
        out = guided.solve(k, {}, TARGET, Policy({'button': A}), depth=1, seed=2)
        self.assertEqual(out['stats']['pending_candidates'], 2)
        self.assertEqual(out['axes'][0]['buttons'], [B])
        self.assertEqual(out['axes'][0]['price']['status'], 'pass')
        self.assertIn(digest([B]), {a['buttons_sha256'] for a in out['stats']['pending_checks']})
        self.assertEqual(out['stats']['pending_checks'][0]['warm_low'], 0)
        self.assertEqual(out['stats']['pending_checks'][0]['warm_high'], 1)

    def test_distinct_prefix_batch_and_expensive_confirmation_bound(self):
        choices = [button(f'target-{i}') for i in range(5)]

        def evaluate(b, c, f):
            if not b:
                return frame(choices)
            if b[0] == choices[0]:
                return frame('loss', at=1)
            if len(b) == 1:
                return frame([A, B], at=1)
            return frame(9, 'budget', at=2)

        k = Kernel(evaluate)
        net = Policy({'button': choices[0]})
        out = guided.solve(k, {}, TARGET, net, simulations=5, top=1, depth=2, batch_size=3)
        self.assertEqual(out['stats']['max_batch'], 3)
        self.assertEqual(len(out['stats']['branches']), 9)
        self.assertEqual(out['stats']['verified'], 3)
        self.assertEqual(out['stats']['model_calls'], len(net.calls))
        self.assertEqual(out['stats']['model_samples'], sum(net.calls))
        self.assertTrue(all(not f for _, _, f, cold in k.calls if cold))
        self.assertEqual(out['axes'][0]['price']['status'], 'unknown')
        self.assertEqual(out['stats']['selected']['status'], 'fail')

    def test_late_pin_has_a_real_ancestor_and_is_never_a_cold_condition(self):
        pin = dict(after=0, id=DRAW, value='true')

        def evaluate(b, cap, f):
            if not b:
                return frame([A, B])
            if b == [A]:
                return frame('loss', at=1)
            if b == [B]:
                return frame([A], 'off_focus' if f else [A], at=1)
            return frame(5, 'off_focus' if f else 7, at=2)

        class PinPolicy(Policy):
            def predict_batch(self, samples):
                return [([10 if a == {'focus': pin} else 3 if a.get('button') == A else 1 for a in actions],
                         .5, 5) for b, actions in samples]

        k = Kernel(evaluate)
        out = guided.solve(k, {}, TARGET, PinPolicy(), depth=2, simulations=3, top=2)
        self.assertGreater(out['stats']['guided_focus'], 0)
        self.assertTrue(any(b == [B] and f == [pin] for b, _, f, _ in k.calls))
        self.assertTrue(all(not f for _, _, f, cold in k.calls if cold))
        self.assertEqual(out['axes'][0]['price']['low'], 1.)
        self.assertIsNone(out['condition'])
        self.assertEqual(sum(b == [B, A] and cold for b, _, _, cold in k.calls), 1)

    def test_uniform_guided_is_an_actual_no_model_control(self):
        k = Kernel(lambda b, c, f: frame(5, at=1) if b else frame([A, B]))
        out = guided.solve(k, {}, TARGET, None, simulations=2)
        self.assertEqual(len(out['axes']), 2)
        self.assertEqual(out['stats']['model_samples'], 0)
        self.assertEqual(out['stats']['inference_seconds'], 0.)
        self.assertEqual(out['stats']['method'], 'guided')


if __name__ == '__main__':
    unittest.main()
