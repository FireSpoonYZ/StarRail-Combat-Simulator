"""Direct finite history partitions, independent of the Rust host and policy."""

from copy import deepcopy
import math
import unittest

from pricing import price, validate_condition


TARGET = dict(alpha=.5, av=10, cycles=1)
ID = dict(kind="RandomConfig", wave=1, turn=0, attack=1, actor="A", spawn=1,
          ability="draw", path=[0], target=None, target_spawn=0, occurrence=0)
A = dict(after=0, id=ID)
B = dict(after=1, id=dict(ID, path=[1]))


def point(event, **weights):
    return dict(event, candidates=[dict(value=v, probability=p) for v, p in weights.items()])


def row(w, trail, status="win", av=10, turns=(0, 1)):
    return dict(w=w, trail=trail, status=status, at=1, av=av, turns=list(turns))


def binary(p=.5, other="loss"):
    return dict(points=[point(A, yes=p, no=1-p)], rows=[row(p, [[0, 0]]), row(1-p, [[0, 1]], other)])


def must(event, value):
    return {"must": dict(event, values=[value])}


class PricingTests(unittest.TestCase):
    def test_binary64_draw_vs_decimal_threshold_no_epsilon(self):
        for p, alpha, status in [(.5, .5, "pass"), (.7, .7, "fail"),
                                 (math.nextafter(.7, 1), .7, "pass"), (.8, .8, "pass")]:
            frame = binary(p)
            frame["rows"][0]["w"] += 1e-14  # The serialized diagnostic must not move the decision.
            q = price(frame, dict(TARGET, alpha=alpha))
            self.assertEqual(q["status"], status)
            self.assertEqual(q["av"], 10 if status == "pass" else None)
        frame = binary(1e-18, "win")
        frame["rows"][0]["status"] = "loss"
        self.assertEqual(price(frame, dict(TARGET, alpha=1))["status"], "fail")

    def test_mixed_clocks_native_rounds_early_and_late(self):
        frame = dict(points=[point(A, a=.125, b=.25, c=.125, d=.125, e=.25, f=.125)], rows=[
            row(.125, [[0, 0]], av=10), row(.25, [[0, 1]], av=6), row(.125, [[0, 2]], av=6),
            row(.125, [[0, 3]], "early", av=1), row(.25, [[0, 4]], av=2, turns=(1, 1)),
            row(.125, [[0, 5]], av=math.nextafter(10, 11))])
        q = price(frame, TARGET)
        self.assertEqual((q["status"], q["low"], q["av"]), ("pass", .5, 10))
        self.assertEqual([t["mass"] for t in q["times"]], [.375, .125, .125])
        self.assertEqual(price(frame, dict(TARGET, alpha=.375))["av"], 6)
        self.assertIsNone(price(frame, dict(TARGET, alpha=.625))["av"])

    def test_unknown_bounds_and_hard_evidence(self):
        for status in ("unknown", "budget", "off_focus"):
            frame = binary(.25, status)
            q = price(frame, TARGET)
            self.assertEqual((q["status"], q["low"], q["high"], q["unknown"]), ("unknown", .25, 1, .75))
            self.assertIsNone(q["conditional"])
            self.assertIsNone(q["explanation"])
            self.assertEqual(q["unknown_by_status"], {key: .75 if key == status else 0
                                                      for key in ("unknown", "budget", "off_focus")})
            q = price(frame, TARGET, must(A, "yes"))
            self.assertEqual((q["status"], q["high"], q["conditional"]), ("fail", .25, 1))
            self.assertEqual(q["evidence"], [.25, .25])
            q = price(frame, TARGET, {"not": must(B, "x")})
            self.assertEqual((q["evidence"], q["high"]), ([.25, 1], 1))
            self.assertEqual(price(frame, TARGET, must(dict(B, after=0), "x"))["high"], 0)
        partial = price(binary(.75, "budget"), TARGET)
        self.assertEqual((partial["status"], partial["av"], partial["unknown"]), ("pass", 10, .25))
        self.assertIsNone(partial["explanation"])

    def test_unresolved_positive_mass_below_float_range(self):
        points = [point(event, rare=1e-200, common=1.) for event in (A, B)]
        frame = dict(points=points, rows=[row(1., [[0, 1]]), row(1e-200, [[0, 0], [1, 1]]),
                                          row(0., [[0, 0], [1, 0]], "budget")])
        for alpha, status in ((1, "unknown"), (.8, "pass")):
            q = price(frame, dict(TARGET, alpha=alpha))
            self.assertEqual((q["status"], q["unknown"], q["has_unknown"]), (status, 0., True))
            self.assertIsNone(q["explanation"])

    def test_same_id_different_odds_missing_draw_and_overlapping_or(self):
        frame = dict(points=[point(A, x=.25, y=.5, z=.25), point(B, a=.25, b=.75), point(B, a=.5, b=.5)],
                     rows=[row(.0625, [[0, 0], [1, 0]]), row(.1875, [[0, 0], [1, 1]]),
                           row(.25, [[0, 1], [2, 0]]), row(.25, [[0, 1], [2, 1]]), row(.25, [[0, 2]])])
        choose = must(B, "a")
        q = price(frame, TARGET, {"or": [choose, {"and": [choose, must(A, "x")]}]})
        self.assertEqual(q["natural"], [1, 1])
        self.assertEqual((q["low"], q["evidence"], q["conditional"]), (.3125, [.3125, .3125], 1))
        self.assertEqual(q["explanation"], {"events": [B], "any_of": [[[0, "a"]]]})
        self.assertEqual(price(frame, TARGET, {"if": choose["must"]})["low"], .5625)
        self.assertEqual(price(frame, TARGET, {"not": choose})["low"], .6875)
        self.assertIsNone(price(frame, TARGET, must(A, "absent"))["conditional"])
        self.assertIsNone(price(frame, TARGET, explain=False)["explanation"])

    def test_certificates_exact_and_irredundant_for_all_two_draw_truth_tables(self):
        frame = dict(points=[point(A, x=.5, y=.5), point(B, x=.5, y=.5)],
                     rows=[row(.25, [[0, a], [1, b]]) for a in range(2) for b in range(2)])
        for truth in range(16):
            for i, r in enumerate(frame["rows"]):
                r["status"] = "win" if truth & (1 << i) else "menu"
            cert = price(frame, TARGET)["explanation"]
            events, clauses = cert["events"], cert["any_of"]

            def match(candidate):
                result = 0
                for i, r in enumerate(frame["rows"]):
                    values = ["xy"[r["trail"][[A, B].index(e)][1]] for e in events]
                    if any(all(values[j] == v for j, v in c) for c in candidate):
                        result |= 1 << i
                return result

            self.assertEqual(match(clauses), truth)
            for i, clause in enumerate(clauses):
                self.assertNotEqual(match(clauses[:i] + clauses[i+1:]), truth)
                for j in range(len(clause)):
                    reduced = deepcopy(clauses)
                    del reduced[i][j]
                    self.assertNotEqual(match(reduced), truth)

    def test_reject_missing_mass_double_count_and_corrupt_weights(self):
        cases = [binary() for _ in range(6)]
        cases[0]["rows"].pop()
        cases[1]["rows"][1]["trail"] = [[0, 0]]
        cases[2]["rows"][0]["w"] = .51
        cases[3]["rows"][0]["trail"] = [[-1, 1]]
        cases[4]["rows"][0]["trail"] *= 2
        cases[5]["points"][0]["candidates"][0]["probability"] = math.nan
        for frame in cases:
            with self.assertRaises(ValueError):
                price(frame, TARGET)

    def test_validate_conditions(self):
        validate_condition(None)
        validate_condition(must(A, "x"))
        for field, limit in (("wave", 2**31), ("turn", 2**63)):
            for value in (-limit, limit - 1, -limit - 1, limit):
                spec = dict(A, id=dict(ID, **{field: value}), values=["x"])
                if -limit <= value < limit:
                    validate_condition({"if": spec})
                else:
                    with self.assertRaises(ValueError):
                        validate_condition({"if": spec})
        for bad in ({}, {"or": []}, {"and": [None]}, {"not": None}, {"focus": A},
                    must(dict(A, after=True), "x"), must(dict(A, id={"kind": "Crit"}), "x"),
                    {"if": dict(A, values=[])}, must(A, 1)):
            with self.assertRaises(ValueError):
                validate_condition(bad)


if __name__ == "__main__":
    unittest.main()
