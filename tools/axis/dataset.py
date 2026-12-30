"""Frozen v0 MoC inputs. Run this file to audit the split; training reads only train/dev.

混沌 1038 上路：通常是 30128011，alt-stage2 为 30128021，silver 为 30128041。
全员 80 级、满可用行迹、初能比 50%，初始 BP 2 或 3；秘技属于建局输入。
base 是强配练习题，非平民标杆（尤其 dot 全 E6S5、carry 主位 E6S5）。
normal 是另一套配装，不保证低星。dev/test 固定 base 队伍、关卡、星魂及资源，
只换遗器副词条；alt 为整组留出，可有共同辅助。下方自检列出逐套初始资源和星级。
"""

import json
from pathlib import Path

_ROOT = Path(__file__).resolve().parents[2]
_DIR = Path("examples/axis-search")
_TEAMS = ("break", "carry", "dot", "silver")
_VARIANTS = {
    "train": ("base", "normal"),
    "dev": ("dev",),
    "test": ("test",),
    "holdout": ("base", "normal", "stage2", "feixiao"),
}
_RESERVED = {1013, 1314, 1220}  # 黑塔、翡翠、飞霄


def load_split(split: str) -> list[dict]:
    """Return manifest rows with `config` added. Never open inputs from another split."""
    if split not in _VARIANTS:
        raise ValueError(f"unknown split: {split}")
    teams = ("alt",) if split == "holdout" else _TEAMS
    allowed = {}
    for team in teams:
        for variant in _VARIANTS[split]:
            name = f"{team}-{variant}"
            path = (_DIR / f"{name}.json").as_posix()
            allowed[name] = (team, path, {"alpha": 0.8, "av": 180, "cycles": 0})
            if team == "silver":
                for p in (70, 80):
                    allowed[f"{name}-{p}"] = (team, path, {"alpha": p / 100, "av": 56, "cycles": 0})
    rows = json.loads((_ROOT / _DIR / "split.json").read_text(encoding="utf-8"))
    result = []
    for row in rows:
        if row["split"] != split:
            continue
        if set(row) != {"name", "team", "split", "path", "target"}:
            raise ValueError(f"unexpected fields in {split} entry")
        path = row["path"]
        if allowed.pop(row["name"], None) != (row["team"], path, row["target"]):
            raise ValueError(f"duplicate or unexpected {split} task: {row['name']}")
        config = json.loads((_ROOT / path).read_text(encoding="utf-8"))
        fields = {"avatars", "stageId", "endgame", "training", "initialBP", "maxTurns", "elationDamage"}
        if set(config) - {"preBattle"} != fields:
            raise ValueError(f"expected only a BattleInput: {path}")
        ids = {a["id"] for a in config["avatars"]}
        if len(config["avatars"]) != 4 or len(ids) != 4 or bool(ids & _RESERVED) != (split == "holdout"):
            raise ValueError(f"invalid roster: {path}")
        result.append({**row, "config": config})
    if allowed:
        raise ValueError(f"missing {split} tasks: {list(allowed)}")
    return result


def _gear(config: dict) -> tuple:
    # Reordering slots, changing the encounter, initial BP or eidolons isn't new gear.
    members = []
    for a in config["avatars"]:
        relics = []
        for r in a["relics"]:
            subs = sorted((s["affixId"], s["count"], s["steps"]) for s in r["subs"])
            relics.append((r["id"], r["level"], r["mainAffixId"], tuple(subs)))
        cone = (a["lightConeId"], a["lightConeRank"], a["lightConeLevel"])
        members.append((a["id"], cone, tuple(sorted(relics))))
    return tuple(sorted(members))


def check_splits() -> None:
    """Check all frozen inputs independently of training, without simulating a battle."""
    gear_paths = {}
    bases = {}
    for split in _VARIANTS:
        rows = load_split(split)
        configs = {row["path"]: row["config"] for row in rows}
        print(f"{split}: {len(configs)} configs, {len(rows)} tasks")
        for path, cfg in configs.items():
            stem = Path(path).stem
            team = stem.split("-")[0]
            other = gear_paths.setdefault(_gear(cfg), path)
            if other != path:
                raise ValueError(f"duplicate loadout: {path}, {other}")
            party = cfg["avatars"]
            if split != "holdout":
                ids = [a["id"] for a in party]
                if bases.setdefault(team, ids) != ids:
                    raise ValueError(f"changed roster: {path}")
            ranks = " ".join(f"{a['id']}:E{a['rank']}S{a['lightConeRank']}" for a in party)
            print(f"  {stem}: {cfg['stageId']} BP{cfg['initialBP']} {ranks}")


if __name__ == "__main__":
    check_splits()
