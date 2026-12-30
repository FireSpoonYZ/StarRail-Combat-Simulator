"""Fixed-prefix beam tests without a data index, trained weights or saved solutions."""

from contextlib import redirect_stderr, redirect_stdout
from functools import partial
from hashlib import sha256
from io import StringIO
import json
from pathlib import Path
from tempfile import TemporaryDirectory
import unittest
from unittest.mock import patch

import axis
import beam
from test_search import A, B, DRAW, Kernel, Policy, TARGET, button, frame


def menu(*outcomes, hp=100, av=0, at=0):
    f = frame(*outcomes, at=at)
    for view in f["views"]:
        view.update(av=av, bp=1, units=[dict(is_enemy=True, hp=hp, max_hp=100),
                                      dict(is_enemy=False, energy=0, max_energy=0)])
    return f


class BeamTests(unittest.TestCase):
    def test_expand_distinct_openings_before_delayed_reward(self):
        def evaluate(buttons, cap, pins):
            if not buttons:
                return menu([A, B])
            if len(buttons) < 3:
                return menu([A, B], hp=5 if buttons[0] == A else 95, at=len(buttons))
            return frame(12 if buttons[0] == B else "loss", at=3)

        k = Kernel(evaluate)
        report = beam.solve(k, {}, TARGET, width=2, depth=3)
        self.assertEqual(report["axes"][0]["buttons"][0], B)
        self.assertEqual(report["axes"][0]["price"]["status"], "pass")
        self.assertEqual(report["stats"]["verified"], 1)
        self.assertEqual(report["stats"]["probes"], len(k.calls))
        self.assertEqual(report["stats"]["depth_reached"], 3)

    def test_whole_sources_bindings_and_pins_never_splice_or_renormalize(self):
        other = button("C", {"Confirm": {"step": 1, "press": 2}})

        def evaluate(buttons, cap, pins):
            if not buttons:
                return menu([A, dict(reversed(A.items()))], [B, other])
            if pins:
                self.assertEqual(pins, [dict(after=0, id=DRAW, value="true" if buttons == [A] else "false")])
            off = "off_focus" if pins else "illegal"
            return frame(10, off, at=1) if buttons == [A] else frame(off, 6, at=1)

        for focus in (True, False):
            k = Kernel(evaluate)
            out = beam.solve(k, {}, TARGET, top=3, focus=focus)
            self.assertEqual([a["buttons"] for a in out["axes"]], [[A], [B], [other]])
            self.assertEqual([a["price"]["low"] for a in out["axes"]], [.6, .4, .4])
            self.assertEqual(out["stats"]["passed"], 0)
            self.assertEqual(out["stats"]["pinned_probes"], 3 if focus else 0)
            self.assertEqual(out["stats"]["verified"], 3)
            self.assertEqual(out["stats"]["chances"], len(k.calls))
            self.assertFalse(any(f for _, _, f, cold in k.calls if cold or not focus))

    def test_hard_condition_is_joint_and_verification_can_stop_early(self):
        condition = {"must": {"after": 0, "id": DRAW, "values": ["true"]}}

        def evaluate(buttons, cap, pins):
            if not buttons:
                return menu([A, B], [A, B])
            return frame(9, "off_focus" if pins else 12, at=1)

        for alpha, limit, count, status in ((.8, 1, 1, "fail"), (.8, 2, 2, "fail"), (.55, 2, 1, "pass")):
            out = beam.solve(Kernel(evaluate), {}, dict(TARGET, alpha=alpha), condition=condition, verify_limit=limit)
            self.assertEqual(out["condition"], condition)
            self.assertEqual(out["stats"]["verified"], count)
            self.assertEqual(out["stats"]["expanded"], count)
            self.assertEqual(len(out["axes"]), 1)
            q = out["axes"][0]["price"]
            self.assertEqual((q["natural"], q["conditional"], q["low"], q["status"]), ([1, 1], 1, .6, status))

    def test_cold_replay_can_reveal_winner_or_refute_warm_result(self):
        def evaluate(buttons, cap, pins):
            if not buttons:
                return menu([A], [A])
            return menu([B], "off_focus" if pins else 12, at=1)

        result = beam.solve(Kernel(evaluate), {}, dict(TARGET, alpha=.35), depth=1)
        self.assertEqual(result["axes"][0]["price"]["low"], .4)

        def insufficient(buttons, cap, pins):
            if not buttons:
                return menu([A])
            return menu([B], 7 if cap > 1 else "budget", at=1)

        result = beam.solve(Kernel(insufficient), {}, dict(TARGET, alpha=.35), depth=1, cap=12, verify_cap=1)
        q = result["axes"][0]["price"]
        self.assertEqual((q["low"], q["high"], q["unknown"], q["status"]), (0, .4, .4, "unknown"))
        self.assertEqual(result["stats"]["passed"], 0)

    def test_unfinished_menu_never_becomes_a_failed_solution(self):
        k = Kernel(lambda b, cap, f: menu([A], av=25 if b else 0, at=len(b)))
        for depth in (0, 5):
            result = beam.solve(k, {}, TARGET, depth=depth)
            self.assertEqual(result["stats"]["late"], int(depth > 0))
            self.assertEqual(result["axes"], [])
            self.assertIn("不能据此推断无解", beam.render(result))

    def test_zero_cap_retry_bound_and_entry_only_win(self):
        for cap, budgets in ((0, [0, 0]), (4, [4, 8, 0])):
            k = Kernel(lambda b, budget, f: frame("budget"))
            out = beam.solve(k, {}, TARGET, cap=cap, verify_cap=0)
            self.assertEqual([n for _, n, _, _ in k.calls], budgets)
            self.assertEqual(out["axes"][0]["price"]["unknown"], 1)
        out = beam.solve(Kernel(lambda b, c, f: frame(0)), {}, TARGET, depth=0)
        self.assertEqual(out["axes"][0]["buttons"], [])
        self.assertEqual(out["axes"][0]["price"]["status"], "pass")

    def test_underflowed_menu_is_kept_and_unresolved_mass_is_not_rounded_away(self):
        def rare(buttons, cap, pins):
            if not buttons:
                return menu([A])
            f = menu([B], at=len(buttons))
            leaf = f["rows"].pop()
            for i in range(180):
                f["points"].append(dict(after=1, id=dict(DRAW, occurrence=i), candidates=[
                    dict(value="true", probability=1/64), dict(value="false", probability=63/64)]))
                f["rows"].append(dict(w=leaf["w"] * 63/64, at=1, trail=leaf["trail"] + [[i, 1]], status="loss"))
                leaf["trail"].append([i, 0])
                leaf["w"] /= 64
            self.assertEqual(leaf["w"], 0.)
            if len(buttons) == 2:
                leaf.update(status="win" if pins else "budget", view=None, av=15, turns=[0])
            f["rows"].append(leaf)
            return f

        k = Kernel(rare)
        out = beam.solve(k, {}, TARGET, depth=2, cap=180)
        self.assertEqual(out["axes"][0]["buttons"], [A, B])
        self.assertEqual(len(k.calls[-2][2]), 180)
        q = out["axes"][0]["price"]
        self.assertEqual((q["unknown"], q["has_unknown"], q["status"]), (0., True, "fail"))

    def test_cli_report_roundtrips_through_axis_verify_and_refuses_overwrite(self):
        anchor = dict(actor="A", wave=1, turn=1, action=1, spawn=1, occurrence=0, window="Opening", source="Turn")
        wait = {"step": {"anchor": anchor, "command": "Wait"}, "binding": None}
        k = Kernel(lambda b, cap, f: frame(9, 12, at=1) if b else menu([wait]))
        condition = {"must": {"after": 0, "id": DRAW, "values": ["true"]}}
        with TemporaryDirectory() as tmp, patch.object(beam, "Kernel") as kernel:
            config, hard, folder = (Path(tmp) / name for name in ("input.json", "hard.json", "results"))
            config.write_text("{}", encoding="utf-8")
            hard.write_text(json.dumps(condition), encoding="utf-8")
            args = [str(config), "--out", str(folder), "--condition", str(hard), "--no-focus", "--alpha", ".5"]
            kernel.return_value.__enter__.return_value = k
            with redirect_stdout(StringIO()):
                beam.main(args)
            source = folder / "report.json"
            report = axis.read_json(source)
            self.assertIn("无网束搜索", (folder / "report.md").read_text(encoding="utf-8"))
            self.assertEqual(report["condition"], condition)
            self.assertFalse(report["stats"]["focus"])
            verify = axis.parser().parse_args(["verify", str(source), "--out", str(folder / "verify"), "--cap", "512"])
            k.probe = partial(k.probe, focus=())  # Mirror the real bridge's default in axis.verify.
            self.assertEqual(axis.verify(verify, k)["axes"], report["axes"])
            with self.assertRaises(SystemExit), redirect_stderr(StringIO()):
                beam.main(args)
            kernel.assert_called_once()
            self.assertEqual(axis.read_json(source), report)

    def test_training_backtracks_same_cold_winner_only_over_tried_buttons(self):
        other = button("C", {"Confirm": {"step": 1, "press": 2}})

        def evaluate(buttons, cap, pins):
            self.assertFalse(pins)
            if not buttons:
                return menu([A, B, other])
            if len(buttons) == 1:
                return menu([A, other, B], hp=50 if buttons == [other] else 100, at=1)
            if buttons == [other, other]:
                return frame(8, 10, at=2) if cap == 512 else frame(6, at=2)
            return frame(5, "loss", at=2)

        class Encoder:
            def encode(self, config, target, buttons, frame, actions, focus):
                assert not focus and frame["rows"][0]["at"] == len(buttons)
                return buttons, actions

        k = Kernel(evaluate)
        out = beam.solve(k, {}, TARGET, policy=Encoder(), focus=False)
        path = [other, other]
        digest = sha256(json.dumps(path, sort_keys=True).encode()).hexdigest()
        self.assertEqual(list(out["accepted"]), [digest])
        self.assertEqual(out["axes"][0]["buttons"], path)
        self.assertEqual(out["stats"]["training_menu_sizes"], [3, 2])
        self.assertEqual(out["stats"]["verified"], 2)
        for i, ((prefix, actions), pi, p, av) in enumerate(out["accepted"][digest]):
            self.assertEqual(prefix, path[:i])
            tried = [b[-1] for b, _, _, cold in k.calls if not cold and b and b[:-1] == prefix]
            self.assertEqual(actions, [{"button": b} for b in tried])
            self.assertEqual(actions[pi.index(max(pi))], {"button": path[i]})
            self.assertAlmostEqual(max(pi), .5 + .5 / len(actions))
            self.assertAlmostEqual(sum(pi), 1.)
            self.assertEqual((p, av), (1., 10))
        control = Kernel(evaluate)
        reference = beam.solve(control, {}, TARGET, focus=False)
        self.assertEqual(k.calls, control.calls)
        self.assertEqual(out["axes"], reference["axes"])
        self.assertNotIn("accepted", reference)
        self.assertNotIn("training_menu_sizes", reference["stats"])

    def test_training_menu_keeps_greedy_order_when_probe_order_differs(self):
        def evaluate(buttons, cap, pins):
            if not buttons:
                f = menu([A], [B])
                f["rows"].reverse()
                return f
            return frame(5, "illegal", at=1) if buttons == [A] else frame("illegal", 6, at=1)

        k = Kernel(evaluate)
        out = beam.solve(k, {}, dict(TARGET, alpha=.35), policy=Policy(), focus=False)
        self.assertEqual([b for b, _, _, cold in k.calls if b and not cold], [[A]])
        self.assertEqual(out["stats"]["training_menu_sizes"], [1])
        # The higher-mass menu is tried first. A later full-path winner needs the greedy B,A order.
        def second_wins(buttons, cap, pins):
            return frame("loss", at=1) if buttons == [A] else evaluate(buttons, cap, pins)

        out = beam.solve(Kernel(second_wins), {}, dict(TARGET, alpha=.35), policy=Policy(), focus=False)
        ((_, actions, _), pi, p, av), = next(iter(out["accepted"].values()))
        self.assertEqual(actions, [{"button": B}, {"button": A}])
        self.assertEqual((pi, p, av), ([.75, .25], .4, 6))

    def test_training_masks_unknown_even_on_pass_and_never_appends_stop(self):
        for terminal in (frame(7, "budget", at=1), frame("loss", at=1), menu([A], at=1), frame(0)):
            k = Kernel(lambda b, cap, f: terminal if b or terminal["rows"][0]["at"] == 0 else menu([A]))
            report = beam.solve(k, {}, dict(TARGET, alpha=.5), focus=False, policy=Policy(), depth=1)
            self.assertEqual(report["accepted"], {})
            self.assertEqual(report["stats"]["training_menu_sizes"], [])
        k = Kernel(lambda b, cap, f: menu([A]))
        for options in ({}, {"focus": False, "top": 2},
                        {"focus": False, "condition": {"must": dict(after=0, id=DRAW, values=["true"])}}):
            with self.assertRaises(ValueError):
                beam.solve(k, {}, TARGET, policy=Policy(), **options)

    def test_invalid_budgets_and_conditions_are_rejected_before_loading(self):
        k = Kernel(lambda *_: self.fail("unexpected probe"))
        for options in (dict(depth=-1), dict(cap=True), dict(width=0), dict(top=0), dict(verify_limit=0),
                        dict(seed=-1), dict(verify_cap=-2), dict(condition={"must": {}})):
            with self.assertRaises(ValueError):
                beam.solve(k, {}, TARGET, **options)


if __name__ == "__main__":
    unittest.main()
