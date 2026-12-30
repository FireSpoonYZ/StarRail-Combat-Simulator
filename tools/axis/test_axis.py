"""CLI input integrity and cold verification without a simulator process."""

import argparse
import json
from pathlib import Path
import tempfile
import unittest
from unittest.mock import Mock

import axis


class AxisTests(unittest.TestCase):
    def setUp(self):
        folder = tempfile.TemporaryDirectory()
        self.addCleanup(folder.cleanup)
        self.folder = Path(folder.name)
        self.input = self.folder / "input.json"
        self.args = axis.parser().parse_args(["verify", str(self.input), "--out", str(self.folder / "out")])

    def test_reject_duplicate_keys_and_nonfinite_numbers(self):
        for text in ('{"skillTree":{"123":1,"123":2}}', '[NaN]', '[1e999]'):
            self.input.write_text(text, encoding="utf-8")
            with self.assertRaises(ValueError):
                axis.read_json(self.input)

    def test_target_round_trip_rejects_precision_loss_in_flags_and_reports(self):
        self.assertEqual(axis.target_number("5.000e-1"), .5)
        for value in ("0.50000000000000001", "1.0000000000000001", "1e-999"):
            with self.assertRaises(argparse.ArgumentTypeError):
                axis.target_number(value)
            for key in ("alpha", "av"):
                self.input.write_text('{"target":{"' + key + '":' + value + '}}', encoding="utf-8")
                with self.assertRaises(ValueError):
                    axis.read_json(self.input)
        self.input.write_text('{"initialEnergyRatio":0.50000000000000001}', encoding="utf-8")
        self.assertEqual(axis.read_json(self.input)["initialEnergyRatio"], .5)

    def test_no_overwrite(self):
        self.args.out.mkdir()
        old = self.args.out / "report.json"
        old.write_bytes(b"frozen")
        with self.assertRaises(FileExistsError):
            axis.run(self.args)
        self.assertEqual(old.read_bytes(), b"frozen")
        self.assertFalse((self.args.out / "report.md").exists())

    def test_do_not_synthesize_missing_anchors_or_bindings(self):
        for anchor, cmd in (({}, "Wait"), ({"source": "Turn"}, "Confirm")):
            with self.assertRaises(ValueError):
                axis.selected([{"step": {"anchor": anchor, "command": cmd}, "binding": None}], 1)
        with self.assertRaises(ValueError):
            axis.selected({"axes": []}, None)
        with self.assertRaises(ValueError):
            axis.selected([], 0)

    def test_only_canonical_commands_and_confirmation_bindings(self):
        anchor = dict(wave=1, turn=1, actor="A", spawn=1, action=1,
                      window="BeforeAction", occurrence=0, source="Turn")
        cast = {"Cast": dict(actor="A", kind="Skill", skill_key="Skill02", targets=["B", "B"])}
        confirm = dict(anchor, window="Confirm", source={"Confirm": dict(insert=None, step=1, press=1)})
        for cmd, binding in (("Wait", None), (cast, None), ("Confirm", cast)):
            step = {"anchor": confirm if binding else anchor, "command": cmd}
            buttons = [{"step": step, "binding": binding}]
            self.assertIs(axis.check_buttons(buttons), buttons)
        for cmd, binding in (({"Wait": None}, None), ("Wait", cast), ("Confirm", None),
                             ("Confirm", dict(cast, extra=1)), ({"Cast": []}, None),
                             ({"Cast": dict(cast["Cast"], targets="B")}, None)):
            with self.assertRaises(ValueError):
                axis.check_buttons([{"step": {"anchor": anchor, "command": cmd}, "binding": binding}])

    def test_insert_sources_preserve_even_null_site_fields(self):
        site = dict(wave=1, turn=5, caster=["A", 1], recipient=["A", 1], ability="skill",
                    modifier=None, owner=None, callback=None, path=[0], tags=[], kind="Ultimate", category="Ultimate")
        insert = dict(site=site, ordinal=0)
        for source in ({"Insert": insert}, {"Continuous": dict(insert=insert, step=2)},
                       {"Confirm": dict(insert=insert, step=2, press=1)}):
            anchor = dict(wave=1, turn=5, actor="A", spawn=1, action=9, window=next(iter(source)),
                          occurrence=3, source=source)
            self.assertTrue(axis._anchor(anchor))
            for field in ("ability", "modifier", "owner", "callback"):
                saved = site.pop(field)
                self.assertFalse(axis._anchor(anchor))
                site[field] = saved

    def test_verify_reprices_from_entry_preserving_hard_condition(self):
        event = dict(kind="Crit", wave=1, turn=1, attack=1, actor="A", spawn=1,
                     ability="skill", path=[1], target="B", target_spawn=2, occurrence=0)
        condition = {"must": {"after": 0, "id": event, "values": ["true"]}}
        target = {"av": 80, "alpha": 0.7, "cycles": 1}
        source = {"config": {}, "target": target, "condition": condition,
                  "axes": [{"buttons": [], "price": {"status": "pass"}}]}
        self.input.write_text(json.dumps(source), encoding="utf-8")
        kernel = Mock()
        row = dict(w=1, at=0, trail=[], status="win", view=None, av=70, turns=[0, 1], detail=None)
        kernel.probe.return_value = dict(points=[], rows=[row], windows=[], stats={})
        report = axis.verify(self.args, kernel)
        kernel.load.assert_called_once_with(source["config"])
        kernel.probe.assert_called_once_with([], cap=4096, detail=True, cold=True)
        self.assertEqual(report["target"], target)
        self.assertEqual(report["condition"], condition)
        price = report["axes"][0]["price"]
        self.assertEqual((price["natural"], price["status"], price["high"]), ([1, 1], "fail", 0))


if __name__ == "__main__":
    unittest.main()
