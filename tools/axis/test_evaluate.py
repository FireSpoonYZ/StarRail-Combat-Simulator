import unittest
from unittest.mock import Mock, patch

from evaluate import _outcome, _recheck, summarize


def axis(source, status="pass", unknown=0.0):
    anchor = dict(wave=1, turn=1, actor="UID_1302", spawn=1, action=0,
                  window="BeforeAction", occurrence=0, source=source)
    step = {"anchor": anchor, "command": "Wait"}
    return {"buttons": [{"step": step, "binding": None}], "prediction": {"p": .75, "av": 41},
            "price": {"status": status, "low": .5, "high": .5 + unknown, "unknown": unknown,
                      "av": 40 if status == "pass" else None}}


class EvaluationTest(unittest.TestCase):
    def test_anchors_are_distinct_but_inputs_can_coincide(self):
        row = _outcome([axis("a"), axis("b"), axis("a")])
        self.assertEqual((row["qualified_axes"], row["qualified_inputs"], row["first_buttons"]), (2, 1, 1))
        self.assertEqual((row["p_abs_error"], row["av_abs_error"]), (.25, 1))
        self.assertEqual(_outcome([axis("a", "fail"), axis("b", "unknown", .5)])["any"], "unknown")

    def test_partial_mass_and_missing_axes_are_not_labels(self):
        stats = dict(arm="greedy", seconds=.2, audit_seconds=.1, probes=2, verified=1, chances=3,
                     audit_chances=1, focus_offered=0, focus_visits=0, focus_chosen=0)
        main = dict(stats, split="test", target={"av": 180})
        rows = [{**main, **_outcome([axis("a", unknown=.25)])},
                {**main, "split": "holdout", **_outcome([])},
                {**main, "target": {"av": 56, "alpha": .7}, **_outcome([axis("b")])}]
        groups = summarize(rows)
        main = groups["main"]["greedy"]
        self.assertEqual((main["n"], main["first"]["no_axis"], main["any"]["pass"]), (2, 1, 1))
        self.assertEqual((main["p_mae_n"], main["av_mae_n"], main["p_mae"]), (0, 0, None))
        self.assertEqual(groups["silver_56_70"]["greedy"]["p_mae_n"], 1)

    def test_underflow_is_still_unresolved(self):
        item = axis("Turn")
        self.assertIsNone(_outcome([item], unresolved=True)["p_abs_error"])
        item["price"]["has_unknown"] = True
        self.assertIsNone(_outcome([item])["av_abs_error"])

    def test_recheck_rejects_disagreement(self):
        kernel = Mock()
        kernel.probe.return_value = {"stats": {}, "windows": None}
        item = axis("Turn")
        report = {"config": {}, "target": {}, "condition": None, "axes": [item]}
        with patch.dict("sys.modules", {"pricing": Mock(price=Mock(return_value={"status": "fail"}))}):
            with self.assertRaisesRegex(RuntimeError, "mismatch"):
                _recheck(kernel, report, 7)
        kernel.load.assert_called_once_with({})
        kernel.probe.assert_called_once_with(item["buttons"], cap=7, detail=True, cold=True)


if __name__ == "__main__":
    unittest.main()
