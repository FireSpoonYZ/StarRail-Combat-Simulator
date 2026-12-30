import io
import json
from pathlib import Path
import random
from tempfile import TemporaryDirectory
from types import SimpleNamespace
import unittest
from unittest.mock import Mock, patch

import train


class TrainingTest(unittest.TestCase):
    def test_forced_unknown_is_not_a_replay_update(self):
        policy = Mock()
        known = (1, [1.], 0., None)
        replay = [known]
        result = train.learn(policy, [(2, [1.], None, None)], replay, None, None)
        self.assertEqual((result["samples"], result["usable"], result["updates"]), (1, 0, 0))
        self.assertEqual(replay, [known])
        policy.update.assert_not_called()

    def test_exploration_limits_both_total_and_each_axis(self):
        paths = [[(i, j) for j in range(10)] for i in range(4)]
        for n in (3, 8, 32, 64):
            batch = [None] * n
            count = train._mix(batch, paths, random.Random(1))
            self.assertEqual(count, min(12, n // 4))
            self.assertEqual(len(set(batch[:count])), count)
            for path in paths:
                self.assertLessEqual(sum(x in path for x in batch), 3)

    def test_beam_only_once_after_first_round_for_missing_train_configurations(self):
        def tasks(split):
            names = ("ok", "missing", "missing-extra", "unresolved") if split == "train" else ("dev",)
            return [dict(name=n, split=split, path=n.split("-")[0], target={}, config=n) for n in names]

        def solve(kernel, config, target, policy, **kwargs):
            label = (1., 10.) if config == "ok" else (None, None)
            return dict(axes=[], stats={}, samples=[(0, [.5, .5], *label)] * 4)

        def beam(kernel, config, target, **kwargs):
            self.assertFalse(kwargs["focus"])
            self.assertEqual((kwargs["width"], kwargs["depth"], kwargs["verify_limit"], kwargs["top"]), (14, 24, 16, 1))
            self.assertEqual(policy.update.call_count, 4)
            if config == "unresolved":
                return dict(axes=[], stats={}, accepted={})
            self.assertEqual(config, "missing")
            price = dict(status="pass", low=1., high=1., av=10., unknown=0., times=[], has_unknown=False,
                         unknown_by_status={"budget": 0., "off_focus": 0., "unknown": 0.})
            report = dict(axes=[dict(buttons=[{"step": {"command": "Wait"}}], price=price)], stats={})
            report["accepted"] = {train.outcome(report)["buttons_sha256"]: [(1, [1.], 1., 10.)]}
            return report

        policy = Mock()
        policy.update.return_value = {}
        policy.save.side_effect = lambda path: path.write_text("checkpoint")
        modules = {"dataset": SimpleNamespace(load_split=tasks), "search": SimpleNamespace(solve=solve),
                   "beam": SimpleNamespace(solve=beam)}
        with TemporaryDirectory() as tmp, patch.dict("sys.modules", modules), patch("sys.stdout", io.StringIO()):
            out = Path(tmp) / "run"
            argv = ["--out", str(out), "--rounds", "3", "--updates", "1", "--beam-explore"]
            with patch("sys.stderr", io.StringIO()), self.assertRaises(SystemExit):
                train.arguments([*argv, "--explore-attempts", "1"])
            args = train.arguments(argv)
            out.mkdir()
            log = io.StringIO()
            train.train(args, None, policy, log)
        events = [json.loads(line) for line in log.getvalue().splitlines()]
        sampled = [e for e in events if e["kind"] == "exploration"]
        self.assertEqual([(e["round"], e["task"]) for e in sampled], [(1, "missing"), (1, "unresolved")])
        self.assertEqual(sampled[0]["selected"]["buttons_sha256"], sampled[0]["accepted"][0]["buttons_sha256"])
        self.assertEqual([sum(s[0] for s in call.args[0]) for call in policy.update.call_args_list], [0] * 4 + [1] * 8)

    def test_replay_masks_and_dev_promotion(self):
        def tasks(split):
            self.assertIn(split, ("train", "dev"))
            return [dict(name=split, split=split, target={}, config=split)]

        def solve(kernel, config, target, policy, **kwargs):
            self.assertEqual(config == "train", kwargs["train"])
            self.assertEqual(config == "train", kwargs["simulations"] > 0)
            if config == "train":
                return dict(axes=[], stats={}, samples=[(1, [.4, .6], None, None)])
            self.assertEqual(kwargs["seed"], 480)
            low, av = [(0., None), (.7, None), (.8, 125.), (.8, 120.), (.8, 120.), (.7, None)][policy.update.call_count]
            price = dict(status="pass" if av else "fail", low=low, high=low, av=av, unknown=0., times=[],
                         has_unknown=False, unknown_by_status={"budget": 0., "off_focus": 0., "unknown": 0.})
            return dict(axes=[dict(price=price, buttons=[])], stats={})

        policy = Mock()
        policy.update.return_value = {"loss": 0.}
        policy.save.side_effect = lambda path: path.write_text(str(policy.update.call_count))
        modules = {"dataset": SimpleNamespace(load_split=tasks), "search": SimpleNamespace(solve=solve)}
        with TemporaryDirectory() as tmp, patch.dict("sys.modules", modules), patch("sys.stdout", io.StringIO()):
            out = Path(tmp) / "run"
            args = train.arguments(["--out", str(out), "--rounds", "5", "--updates", "1", "--replay", "1"])
            out.mkdir()
            log = io.StringIO()
            train.train(args, None, policy, log)
            self.assertEqual((out / "best.npz").read_text(), "4")
            self.assertEqual((out / "last.npz").read_text(), "5")
            policy.update.assert_called_with([(1, [.4, .6], None, None)])
            events = [json.loads(line) for line in log.getvalue().splitlines()]
            self.assertEqual([e["promoted"] for e in events if e["kind"] == "validation"],
                             [False, True, True, True, True, False])


if __name__ == "__main__":
    unittest.main()
