"""Synthetic strict-prefix kernels: no saved battle inputs, moves, or model needed."""

import unittest

from search import solve


TARGET = {"alpha": .8, "av": 20, "cycles": 0}
DRAW = {"kind": "Crit", "actor": "A", "spawn": 0, "attack": 1, "path": [1], "wave": 1,
        "turn": 1, "ability": "skill", "target": "B", "target_spawn": 1, "occurrence": 0}
POINT = {"after": 0, "id": DRAW, "candidates": [{"value": "true", "probability": .6},
                                                 {"value": "false", "probability": .4}]}


def button(target, source="Turn"):
    cast = {"Cast": {"actor": "A", "kind": "Skill", "skill_key": "skill", "targets": [target]}}
    return {"step": {"anchor": {"source": source, "wave": 1}, "command": "Confirm"}, "binding": cast}


A, B = button("B"), button("C")


def frame(*outcomes, at=0):
    # One outcome per history: a menu, a winning time, or a kernel status.
    rows, menus = [], []
    for i, outcome in enumerate(outcomes):
        row = dict(w=1, at=at, trail=[], view=None, av=None, turns=[], detail=None)
        if len(outcomes) == 2:
            row.update(w=POINT["candidates"][i]["probability"], trail=[[0, i]])
        if isinstance(outcome, list):
            row.update(status="menu", view=len(menus))
            menus.append(outcome)
        elif isinstance(outcome, str):
            row.update(status=outcome)
        else:
            row.update(status="win", av=outcome, turns=[0])
        rows.append(row)
    return dict(rows=rows, menus=menus, views=[{"anchor": {"wave": 1}} for _ in menus],
                points=[] if len(rows) == 1 else [POINT], stats={"chances": len(rows) - 1})


class Kernel:
    def __init__(self, evaluate):
        self.evaluate = evaluate
        self.calls = []

    def load(self, config):
        self.calls.clear()

    def probe(self, buttons, *, cap, focus, detail, cold):
        self.calls.append((buttons, cap, focus, cold))
        result = self.evaluate(buttons, cap, focus)
        if cold:
            assert not focus and detail
            result["windows"] = [{"min_av": 0, "max_av": 1} for _ in buttons]
        return result


class Policy:
    def __init__(self, preferred=None):
        self.preferred = preferred

    def predict(self, config, target, buttons, frame, actions, focus):
        return [10 if a == self.preferred else 1 for a in actions], .9, 5

    def encode(self, config, target, buttons, frame, actions, focus):
        return buttons, actions, focus


class SearchTests(unittest.TestCase):
    def test_union_respects_whole_binding_and_source_not_best_per_world(self):
        c = button("C", {"Confirm": {"step": 1, "press": 2}})

        def evaluate(buttons, cap, focus):
            if not buttons:
                return frame([A, dict(reversed(A.items()))], [B, c])
            if buttons == [A]:
                return frame(10, "illegal", at=1)
            return frame("illegal", 9, at=1)

        report = solve(Kernel(evaluate), {}, TARGET, None, focus_limit=0, simulations=24)
        self.assertEqual(report["stats"]["root_actions"], 3)
        self.assertEqual(report["stats"]["verified"], 3)
        self.assertEqual([a["price"]["low"] for a in report["axes"]], [.6, .4, .4])
        self.assertTrue(all(a["price"]["status"] == "fail" for a in report["axes"]))

    def test_greedy_uses_one_path_and_removes_search_pin_before_training(self):
        def evaluate(buttons, cap, focus):
            yes, no = (7, 12) if buttons else ([A, B], [A, B])
            return frame(yes, "off_focus" if focus else no, at=len(buttons))

        pin = {"after": 0, "id": DRAW, "value": "true"}
        kernel = Kernel(evaluate)
        out = solve(kernel, {}, TARGET, Policy({"focus": pin}), simulations=0, train=True)
        self.assertEqual([len(b) for b, *_ in kernel.calls], [0, 0, 1, 1])
        self.assertEqual([f for _, _, f, _ in kernel.calls], [[], [pin], [pin], []])
        self.assertEqual(out["stats"]["focus_chosen"], 1)
        self.assertEqual(out["axes"][0]["prediction"], {"p": .9, "av": 5})
        self.assertEqual(out["axes"][0]["windows"], [{"min_av": 0, "max_av": 1}])
        self.assertEqual([s[2:] for s in out["samples"]], [(1, 12), (1, 12)])

    def test_greedy_may_stop_after_button_even_if_pin_hides_the_win(self):
        class StopPolicy(Policy):
            def predict(self, config, target, buttons, frame, actions, focus):
                assert buttons or {"stop": True} not in actions
                return [100 if a.get("focus", {}).get("value") == "true" else
                        99 if "stop" in a else 1 for a in actions], .4, 5

        def evaluate(buttons, cap, focus):
            other = "off_focus" if focus else (5 if buttons else [A])
            return frame([B] if buttons else [A], other, at=len(buttons))

        for limit in (0, 1):
            kernel = Kernel(evaluate)
            out = solve(kernel, {}, dict(TARGET, alpha=.35), StopPolicy(),
                        simulations=0, depth=3, focus_limit=limit)
            self.assertEqual(out["stats"]["focus_chosen"], limit)
            self.assertEqual(out["axes"][0]["buttons"], [A])
            self.assertEqual(out["axes"][0]["price"]["low"], .4)
            self.assertEqual(kernel.calls[-1], ([A], 4096, [], True))

    def test_two_simulations_still_try_a_real_button_after_preferred_pin(self):
        def evaluate(buttons, cap, focus):
            return frame(10, 10, at=1) if buttons else frame([A], "off_focus" if focus else [A])

        pin = {"after": 0, "id": DRAW, "value": "true"}
        kernel = Kernel(evaluate)
        out = solve(kernel, {}, TARGET, Policy({"focus": pin}), simulations=2, train=True)
        self.assertEqual([(b, f) for b, _, f, cold in kernel.calls if not cold],
                         [([], []), ([], [pin]), ([A], [])])
        (_, actions, _), pi, p, av = out["samples"][0]
        self.assertEqual(pi[actions.index({"button": A})], 1)
        self.assertEqual((p, av), (1, 10))

    def test_unwitnessed_stop_is_softened_without_changing_the_price(self):
        def evaluate(buttons, cap, focus):
            return [frame([A]), frame([B], "budget", at=1), frame("unknown", at=2)][len(buttons)]

        out = solve(Kernel(evaluate), {}, TARGET, Policy(), simulations=2, focus_limit=0, train=True)
        (_, actions, _), pi, p, av = out["samples"][1]
        self.assertEqual(actions, [{"button": B}, {"stop": True}])
        self.assertAlmostEqual(pi[1], 1 / 3)
        self.assertEqual((p, av), (None, None))
        self.assertEqual(out["axes"][0]["price"]["unknown"], 1)

    def test_menu_cutoff_is_not_a_failed_axis_or_value_label(self):
        kernel = Kernel(lambda b, cap, f: frame([A, B], at=len(b)))
        out = solve(kernel, {}, TARGET, Policy(), simulations=2, depth=2, train=True)
        self.assertEqual(out["axes"], [])
        self.assertTrue(out["stats"]["truncated"])
        self.assertEqual(len(out["samples"]), 2)
        for (_, actions, _), pi, p, av in out["samples"]:
            self.assertEqual(len(pi), len(actions))
            self.assertAlmostEqual(sum(pi), 1)
            self.assertEqual((p, av), (None, None))

    def test_cutoff_cold_replay_can_reveal_win_hidden_by_budget_or_pin(self):
        for use_pin in (False, True):
            def evaluate(buttons, cap, focus):
                if not buttons:
                    return frame([A], "off_focus" if focus else [A])
                other = "off_focus" if focus else ("budget" if cap == 1 else 12)
                return frame([B], other, at=1)

            pin = {"after": 0, "id": DRAW, "value": "true"}
            out = solve(Kernel(evaluate), {}, dict(TARGET, alpha=.35), Policy({"focus": pin}),
                        simulations=0, depth=1, cap=1, verify_cap=2, focus_limit=int(use_pin))
            self.assertEqual(out["stats"]["focus_chosen"], int(use_pin))
            self.assertEqual(out["stats"]["verified"], 1)
            self.assertEqual(out["axes"][0]["price"]["low"], .4)
            self.assertEqual(out["axes"][0]["price"]["status"], "pass")

    def test_smaller_cold_budget_preserves_unknown_not_warm_success(self):
        def evaluate(buttons, cap, focus):
            return frame([B], 7 if cap == 2 else "budget", at=1) if buttons else frame([A])

        out = solve(Kernel(evaluate), {}, dict(TARGET, alpha=.35), Policy(),
                    simulations=1, depth=1, cap=2, verify_cap=1, train=True)
        self.assertEqual(out["stats"]["warm_unconfirmed"], 1)
        q = out["axes"][0]["price"]
        self.assertEqual((q["status"], q["low"], q["high"]), ("unknown", 0, .4))
        self.assertEqual(out["samples"][0][2:], (None, None))

    def test_cold_unknown_masks_both_heads_even_with_certified_pass(self):
        kernel = Kernel(lambda b, cap, f: frame(8, "unknown", at=1) if b else frame([A]))
        out = solve(kernel, {}, dict(TARGET, alpha=.5), Policy(), train=True, focus_limit=0)
        self.assertEqual(out["axes"][0]["price"]["status"], "pass")
        self.assertEqual(out["samples"][0][2:], (None, None))

    def test_stop_preserves_early_winner_and_hard_condition(self):
        def evaluate(buttons, cap, focus):
            return [frame([A]), frame(7, [B], at=1), frame("early", 9, at=2)][len(buttons)]

        condition = {"must": {"after": 0, "id": DRAW, "values": ["true"]}}
        out = solve(Kernel(evaluate), {}, dict(TARGET, alpha=.5), Policy(), train=True,
                    condition=condition, focus_limit=0, simulations=12)
        self.assertEqual([a["buttons"] for a in out["axes"]], [[A], [A, B]])
        self.assertEqual([a["price"]["low"] for a in out["axes"]], [.6, 0])
        self.assertEqual([s[2:] for s in out["samples"]], [(.6, 7), (.6, 7)])
        self.assertIsNone(out["axes"][0]["prediction"])

    def test_deduplicate_across_focus_and_rank_cold_candidates(self):
        def evaluate(buttons, cap, focus):
            if not buttons:
                return frame([A, B], [A, B])
            return frame(8, 11 if buttons == [A] else 9, at=1)

        kernel = Kernel(evaluate)
        out = solve(kernel, {}, TARGET, None, simulations=40, top=2, seed=12)
        self.assertGreater(out["stats"]["focus_visits"], 0)
        self.assertEqual([a["buttons"] for a in out["axes"]], [[B], [A]])
        self.assertEqual(out["stats"]["verified"], 2)
        self.assertEqual(out["stats"]["chances"], len(kernel.calls))

    def test_training_labels_follow_the_selected_path_not_a_better_cold_sibling(self):
        def evaluate(buttons, cap, focus):
            if not buttons:
                return frame([A, B])
            if buttons == [A]:
                return frame(10, "budget" if cap == 1 else "loss", at=1)
            return frame("budget" if cap == 1 else 8, 8, at=1)

        out = solve(Kernel(evaluate), {}, dict(TARGET, alpha=.55), Policy(), simulations=8,
                    cap=1, verify_cap=2, focus_limit=0, train=True, top=2)
        self.assertEqual([a["buttons"] for a in out["axes"]], [[B], [A]])
        self.assertEqual(out["samples"][0][1:], ([1, 0], .6, 10))

    def test_retry_only_exhausted_budget_never_enlarge_cold_cap(self):
        for cap, verify, expected in [(2, 32, [2, 4, 8, 32]), (8, 3, [8, 3]), (0, 8, [0, 8])]:
            kernel = Kernel(lambda b, n, f: frame("budget"))
            out = solve(kernel, {}, TARGET, None, cap=cap, verify_cap=verify, simulations=0)
            self.assertEqual([c[1] for c in kernel.calls], expected)
            self.assertEqual(out["stats"]["retries"], len(expected) - 2)
            self.assertEqual(out["axes"][0]["price"]["status"], "unknown")


if __name__ == "__main__":
    unittest.main()
