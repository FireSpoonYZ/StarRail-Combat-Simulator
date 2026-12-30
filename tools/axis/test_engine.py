"""Set AXIS_ENGINE_EXE to run the strict host tests with the fixed 4.8.0 data."""

from copy import deepcopy
import io
import json
import math
import os
from pathlib import Path
import unittest
from unittest.mock import patch

from engine import Kernel


class BridgeTests(unittest.TestCase):
    @patch("engine.subprocess.Popen")
    def test_requests_are_explicit_and_failed_reload_invalidates_the_host(self, popen):
        process = popen.return_value
        process.stdin = io.StringIO()
        process.stdout = io.StringIO('{"ok":true}\n{"rows":[]}\n{"error":"bad input"}\n')
        with Kernel() as kernel:
            kernel.load({})
            self.assertEqual(kernel.probe([], cap=0, cold=True), {"rows": []})
            with self.assertRaisesRegex(ValueError, "bad input"):
                kernel.load({})
            with self.assertRaises(ValueError):
                kernel.probe([])
        self.assertEqual([json.loads(line) for line in process.stdin.getvalue().splitlines()], [
            {"Load": {}}, {"Probe": {"buttons": [], "cap": 0, "focus": [], "detail": True, "cold": True}},
            {"Load": {}},
        ])
        process.__exit__.assert_called_once()


def config(name):
    path = Path(__file__).resolve().parents[2] / "examples/axis-search" / f"{name}-base.json"
    return json.loads(path.read_text(encoding="utf-8"))


@unittest.skipUnless(os.getenv("AXIS_ENGINE_EXE"), "needs the Rust host and 4.8.0 data")
class StrictHostTests(unittest.TestCase):
    @classmethod
    def setUpClass(cls):
        cls.kernel = cls.enterClassContext(Kernel(exe=os.environ["AXIS_ENGINE_EXE"]))

    def assert_same_histories(self, warm, cold):
        self.assertEqual(cold["stats"]["replayed"], 1)
        self.assertEqual(cold["stats"]["resumed"], 0)
        for key in ("rows", "points", "views", "menus"):
            self.assertEqual(warm[key], cold[key], key)
        self.assertAlmostEqual(math.fsum(r["w"] for r in warm["rows"]), 1)

    def test_cache_preserves_draws_and_rejects_changed_buttons(self):
        k = self.kernel
        k.load(config("carry"))
        root = k.probe([], cap=0)
        button = next(b for b in root["menus"][0] if isinstance(b["step"]["command"], dict))
        for key in ("source", "binding", "targets"):
            bad = deepcopy(button)
            if key == "source":
                del bad["step"]["anchor"]["source"]
            elif key == "binding":
                bad["binding"] = bad["step"]["command"]
            else:
                bad["step"]["command"]["Cast"]["targets"].reverse()
            rejected = k.probe([bad], cap=0)
            self.assertEqual([(r["status"], r["at"]) for r in rejected["rows"]], [("illegal", 0)])
        cut = k.probe([button], cap=0)
        self.assertEqual(cut["rows"][0]["status"], "budget")
        warm = k.probe([button], cap=8, detail=False)
        self.assertEqual(warm["stats"]["resumed"], 1)
        self.assertGreater(warm["stats"]["chances"], 0)
        self.assertEqual({r["status"] for r in warm["rows"]}, {"menu"})
        self.assert_same_histories(warm, k.probe([button], cap=8, cold=True))
        # The first button belongs to the earlier window. Reject it independently on every fork.
        stale = [button, button]
        warm = k.probe(stale, cap=0)
        self.assertEqual(warm["stats"]["resumed"], len(warm["rows"]))
        self.assertTrue(all(r["at"] == 1 and r["status"] == "illegal" for r in warm["rows"]))
        cold = k.probe(stale, cap=8, cold=True)
        self.assert_same_histories(warm, cold)
        self.assertIsNone(cold["windows"][1])
        self.assertEqual(k.probe(stale, cap=0, cold=True)["rows"][0]["status"], "budget")

    def test_entry_focus_is_not_a_prior_or_a_cache_key_for_unlocked_probes(self):
        k = self.kernel
        k.load(config("silver"))
        partial = k.probe([], cap=1)
        self.assertEqual(partial["stats"]["chances"], 1)
        point = partial["points"][0]
        self.assertEqual(point["after"], 0)
        choice = point["candidates"][0]
        pin = dict(after=0, id=point["id"], value=choice["value"])
        focused = k.probe([], cap=32, focus=[pin])
        excluded = math.fsum(r["w"] for r in focused["rows"] if r["status"] == "off_focus")
        self.assertAlmostEqual(excluded, 1 - choice["probability"])
        button = focused["menus"][0][0]
        cut = k.probe([button], cap=0)
        self.assertEqual([(r["status"], r["w"]) for r in cut["rows"]], [("budget", 1)])
        unlocked = k.probe([], cap=32)
        self.assertEqual({r["status"] for r in unlocked["rows"]}, {"menu"})
        self.assert_same_histories(unlocked, k.probe([], cap=32, cold=True))


if __name__ == "__main__":
    unittest.main()
