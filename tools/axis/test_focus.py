"""Set AXIS_FOCUS_EXE to the built axis_search executable for the live check."""

from copy import deepcopy
import math
import os
import random
import unittest

from focus import proposals


def point(kind="Crit", *, after=1, occurrence=0, weights=None):
    if weights is None:
        weights = {"true": 0.01, "false": 0.99}
    return {
        "after": after,
        "id": {"kind": kind, "path": [2, 4], "occurrence": occurrence},
        "candidates": [{"value": v, "probability": p} for v, p in weights.items()],
    }


class FocusTests(unittest.TestCase):
    def test_all_discrete_kinds_and_rare_outcomes_rotate_into_small_menu(self):
        kinds = ["Crit", "ByRandomChance", "ModifierChance", "RandomConfig", "Retarget",
                 "Bounce", "TargetShuffle", "EnemyTarget", "SetDynamicValueByRandom",
                 "RandomSelectInTargetList"]
        points = [point(k) for k in kinds] + [point(occurrence=i) for i in range(1, 20)]
        frame = {"points": points}
        first = proposals(frame, (), len(kinds))
        self.assertCountEqual([p["id"]["kind"] for p in first], kinds)
        n = len(points) * 2
        seen = [proposals(frame, (), 1, offset=i)[0] for i in range(n)]
        self.assertCountEqual(seen, [{"after": 1, "id": p["id"], "value": c["value"]}
                                    for p in points for c in p["candidates"]])
        self.assertEqual(proposals(frame, (), n + 1, offset=n - 1), seen[-1:] + seen[:-1])

    def test_support_union_retains_slot_identity_and_leaves_odds_untouched(self):
        a = point("RandomSelectInTargetList", weights={"0:A": 0.2, "1:A": 0.8, "2:B": 0})
        b = point("RandomSelectInTargetList", weights={"1:A": 0.3, "2:B": 0.7})
        frame = {"points": [a, b, a], "rows": [{"w": 0.3}, {"w": 0.7}]}
        original = deepcopy(frame)
        result = proposals(frame, ())
        self.assertEqual(frame, original)
        self.assertCountEqual([p["value"] for p in result], ["0:A", "1:A", "2:B"])
        self.assertEqual(set(result[0]), {"after", "id", "value"})
        self.assertEqual(proposals(frame, [result[0]]), [])

    def test_refresh_and_lock_by_full_identity_not_value_or_index(self):
        p = point()
        pin = proposals({"points": [p]}, ())[0]
        again = dict(p, id=dict(reversed(p["id"].items())))
        changed = [point(after=2), point(occurrence=1), dict(p, id=dict(p["id"], path=[2, 5]))]
        frame = {"points": [again, *changed]}
        self.assertEqual(proposals(frame, [pin]), proposals({"points": changed}, ()))
        self.assertEqual(len(proposals(frame, [pin])), 6)
        self.assertEqual(proposals({"points": [again]}, [pin]), [])
        self.assertIn(pin, proposals({"points": [again]}, ()))

    def test_skip_continuous_zero_and_non_choices(self):
        frame = {"points": [point("SetDynamicValueByRandom", weights={"sample": 0}),
                            point("RandomConfig", weights={"0": 0, "1": 1}),
                            point("EnemyTarget", weights={})]}
        self.assertEqual(proposals(frame, ()), [])
        self.assertEqual(proposals({"points": [point()]}, (), 0), [])
        self.assertEqual(proposals({"points": []}, ()), [])

    @unittest.skipUnless(os.getenv("AXIS_FOCUS_EXE"), "needs the Rust host and 4.8 data")
    def test_train_probe_focus_preserves_denominator_and_unlocks(self):
        from dataset import load_split
        from engine import Kernel

        rng = random.Random(480)
        with Kernel(exe=os.environ["AXIS_FOCUS_EXE"]) as kernel:
            for task in load_split("train"):
                kernel.load(task["config"])
                buttons = []
                for _ in range(8):
                    frame = kernel.probe(buttons, cap=8, cold=True)
                    for i, event in enumerate(frame["points"]):
                        if sum(c["probability"] > 0 for c in event["candidates"]) > 1:
                            # End at the first nontrivial draw: it occurs on the full mass.
                            plain = kernel.probe(buttons, cap=i + 1, cold=True)
                            pin = proposals(plain, (), 1)[0]
                            focused = kernel.probe(buttons, cap=i + 1, focus=[pin])
                            cold = kernel.probe(buttons, cap=i + 1, cold=True)
                            self.assertEqual(plain["rows"], cold["rows"])
                            self.assertEqual(plain["points"], cold["points"])
                            self.assertEqual(proposals(focused, [pin]), [])
                            self.assertAlmostEqual(math.fsum(r["w"] for r in focused["rows"]), 1)
                            excluded = math.fsum(r["w"] for r in focused["rows"] if r["status"] == "off_focus")
                            self.assertGreater(excluded, 0)
                            self.assertLess(excluded, 1)
                            candidates = event["candidates"]
                            kept = next(c["probability"] for c in candidates if c["value"] == pin["value"])
                            self.assertAlmostEqual(1 - excluded, kept / math.fsum(c["probability"] for c in candidates))
                            print(task["name"], len(buttons), pin["id"]["kind"], pin["value"], "off_focus", excluded)
                            return
                    if not frame["menus"]:
                        break
                    buttons.append(rng.choice(frame["menus"][0]))
        self.fail("no discrete draw encountered on the training probes")


if __name__ == "__main__":
    unittest.main()
