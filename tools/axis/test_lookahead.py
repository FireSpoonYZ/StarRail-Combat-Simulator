import math
import unittest

from lookahead import _digest, _score, _state, explore
from test_search import A, B, TARGET, Kernel, frame


def menu(buttons, hp=100):
    f = frame(buttons)
    f["views"][0].update(av=0, bp=1, units=[dict(is_enemy=True, hp=hp, max_hp=100, toughness=0, max_toughness=10)])
    return f


class Encoder:
    def encode(self, config, target, buttons, frame, actions, focus):
        assert not focus and all(list(action) == ["button"] for action in actions)
        return buttons, actions


class LookaheadTests(unittest.TestCase):
    def test_whole_trajectory_only_cold_prices_and_deduplicates(self):
        def evaluate(buttons, cap, focus):
            self.assertEqual(focus, [])
            if not buttons:
                return menu([A, B])
            if len(buttons) == 1:
                return menu([A], hp=50 if buttons == [B] else 100)
            return frame(7, 10, at=2) if cap == 50 else frame(5, at=2)

        kernel = Kernel(evaluate)
        r = explore(kernel, {}, TARGET, attempts=2, cap=4, verify_cap=50, policy=Encoder())
        self.assertEqual([a["buttons"] for a in r["axes"]], [[B, A]])
        self.assertEqual(r["stats"]["verified"], 1)
        self.assertEqual(r["stats"]["probes"], 9)
        ((root, pi, p, av), (child, _, p2, av2)) = r["accepted"][_digest([B, A])]
        self.assertEqual((p, av, p2, av2), (1., 10, 1., 10))
        self.assertEqual(root, ([], [{"button": A}, {"button": B}]))
        self.assertGreater(pi[1], .5)
        self.assertAlmostEqual(sum(pi), 1)
        self.assertEqual(child[0], [B])

    def test_winning_sibling_not_used_as_label_and_unresolved_pass_masked(self):
        def evaluate(buttons, cap, focus):
            if not buttons:
                return menu([A, B])
            if cap == 50:
                return frame(8, "unknown", at=1) if buttons == [A] else frame(4, at=1)
            return frame(8, at=1) if buttons == [A] else frame(4, "loss", at=1)

        r = explore(Kernel(evaluate), {}, dict(TARGET, alpha=.5), cap=4, verify_cap=50, attempts=1, policy=Encoder())
        self.assertEqual(r["stats"]["trials"][0]["buttons_sha256"], _digest([A]))
        self.assertEqual(r["axes"][0]["buttons"], [B])
        self.assertEqual(r["axes"][1]["price"]["status"], "pass")
        self.assertTrue(r["axes"][1]["price"]["has_unknown"])
        self.assertFalse(r["accepted"])

    def test_menu_weight_underflow_is_not_a_divisor(self):
        f = menu([A])
        f["rows"][0]["w"] = 0.
        maxima = {1: (1., 1., 1)}
        states, mass = _state(f, maxima)
        self.assertEqual(len(states), 1)
        self.assertTrue(math.isfinite(_score(states, mass, maxima, 0, TARGET, 1., 0.)))

    def test_depth_is_not_loss_and_zero_cap_does_not_loop(self):
        kernel = Kernel(lambda b, c, f: frame("budget") if not c else menu([A]))
        r = explore(kernel, {}, TARGET, cap=0, verify_cap=0, attempts=1, policy=Encoder())
        self.assertEqual(r["stats"]["probes"], 2)
        self.assertEqual(r["axes"][0]["price"]["status"], "unknown")
        self.assertFalse(r["accepted"])
        r = explore(kernel, {}, TARGET, depth=1, attempts=1)
        self.assertFalse(r["axes"])
        self.assertNotIn("accepted", r)


if __name__ == "__main__":
    unittest.main()
