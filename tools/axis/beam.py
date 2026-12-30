"""无网束搜索：让不同固定前缀按公开进度竞争，最终逐串撤锁冷验。"""

import argparse
from dataclasses import dataclass
from hashlib import sha256
import json
import math
from pathlib import Path
import random
from time import perf_counter

import axis
from display import render
from engine import Kernel
from pricing import price, validate_condition
from search import _buttons, _key, _rank, _UNRESOLVED


def _pins(frame, row):
    result = []
    for index, choice in row["trail"]:
        event = frame["points"][index]
        if sum(c["probability"] > 0 for c in event["candidates"]) > 1:
            result.append({"after": event["after"], "id": event["id"],
                           "value": event["candidates"][choice]["value"]})
    return result


def _menus(frame):
    return [r for r in frame["rows"] if r["status"] == "menu"]


def _options(frame):
    # One child per bound button in the union. A supporting trail only guides exploration.
    choices, views = {}, set()
    for row in sorted(_menus(frame), key=lambda r: r["w"], reverse=True):
        index = row["view"]
        if index not in views:
            views.add(index)
            for button in frame["menus"][index]:
                choices.setdefault(_key(button), (button, row))
    return choices.values()


@dataclass(slots=True)
class _Prefix:
    buttons: list
    frame: dict
    opening: int
    waits: int
    view: dict
    score: float = 0
    lanes: tuple = ()
    signature: tuple = ()

    def rank(self, scales, goal):
        # These public-state tradeoffs order probes, never probabilities or value labels.
        view = self.view
        wave, av = view["anchor"]["wave"], view["av"]
        enemies = [u for u in view["units"] if u["is_enemy"]]
        allies = [u for u in view["units"] if not u["is_enemy"]]
        hp = sum(u["hp"] + (u.get("shield") or 0) for u in enemies)
        toughness = sum(u.get("toughness") or 0 for u in enemies)
        energy = sum((u.get("energy") or 0) / (u.get("max_energy") or 1) for u in allies) / max(1, len(allies))
        max_hp, max_toughness, count = scales[wave]
        remaining = .8 * hp / max_hp + .12 * toughness / max_toughness + .08 * len(enemies) / count
        progress, tempo = wave - remaining, av / max(1, goal)
        self.score = progress - .70 * tempo - .015 * self.waits + .025 * energy
        self.lanes = (progress - .2 * tempo, progress - 1.25 * tempo - .04 * self.waits,
                      progress - .65 * tempo + .15 * energy, progress - .4 * tempo - .075 * self.waits)
        self.signature = (self.opening, wave, round(av, 3), round(hp, 1), round(toughness, 2), len(enemies),
                          round(energy, 3), view.get("bp"), view["anchor"].get("actor"), view["anchor"].get("window"))


def _observe(scales, view):
    wave = view["anchor"]["wave"]
    enemies = [u for u in view["units"] if u["is_enemy"]]
    bounds = (sum(u["max_hp"] for u in enemies), sum(u.get("max_toughness") or 0 for u in enemies), len(enemies))
    scales[wave] = tuple(map(max, scales.get(wave, (1, 1, 1)), bounds))


def _trim(nodes, width, rng):
    """Prefer distinct openings and public states. Never merge histories or their mass."""
    rng.shuffle(nodes)
    ranked = sorted(nodes, key=lambda n: n.score, reverse=True)
    chosen, seen, openings = [], set(), set()

    def take(node):
        if node.signature in seen or len(chosen) == width:
            return False
        chosen.append(node)
        openings.add(node.opening)
        seen.add(node.signature)
        return True

    for node in ranked:
        if node.opening not in openings:
            take(node)
    for lane in range(4):
        for node in sorted(nodes, key=lambda n: n.lanes[lane], reverse=True):
            if take(node):
                break
    for node in ranked:
        take(node)
    if len(chosen) < width:
        reserved = {id(n) for n in chosen}
        chosen.extend([n for n in ranked if id(n) not in reserved][:width - len(chosen)])
    return chosen


def solve(kernel, config, target, *, condition=None, width=14, depth=24, cap=12, verify_cap=512,
          verify_limit=16, top=1, seed=480, focus=True, policy=None):
    """Search without a network. Optional policy encodes only this run's first complete winner."""
    start = perf_counter()
    validate_condition(condition)
    if policy is not None and (focus or condition is not None or top != 1):
        raise ValueError("beam training requires focus=False, condition=None and top=1")
    if (type(target["alpha"]) not in (int, float) or not 0 < target["alpha"] <= 1
            or type(target["av"]) not in (int, float) or not 0 <= target["av"] < math.inf
            or type(target["cycles"]) is not int or not 0 <= target["cycles"] < 2 ** 64):
        raise ValueError("invalid target")
    stats = dict(width=width, depth=depth, cap=cap, verify_cap=verify_cap, verify_limit=verify_limit,
                 top=top, seed=seed)
    for name, n in stats.items():
        if type(n) is not int or n < int(name in ("top", "width", "verify_limit")):
            raise ValueError(f"invalid {name}")
    stats.update(method="beam", focus=focus, probes=0, chances=0, expanded=0, pinned_probes=0,
                 verified=0, retries=0, passed=0, late=0, depth_reached=0)
    rng = random.Random(seed)
    scales, fallback, checked, axes, parents = {}, {}, set(), [], {}
    kernel.load(config)

    def probe(buttons, budget, pins=(), *, cold=False):
        frame = kernel.probe(buttons, cap=budget, focus=pins, detail=True, cold=cold)
        stats["probes"] += 1
        stats["chances"] += frame["stats"]["chances"]
        stats["pinned_probes"] += int(bool(pins))
        return frame

    def explore(buttons, pins=()):
        # A pinned replay can consume the initial budget before the first new draw.
        frame = probe(buttons, max(cap, len(pins) + 3) if cap and pins else cap, pins)
        statuses = {r["status"] for r in frame["rows"]}
        if cap and "budget" in statuses and not {"menu", "win"} & statuses:
            pending = max((r for r in frame["rows"] if r["status"] == "budget"), key=lambda r: r["w"])
            pins = _pins(frame, pending) if focus else []
            frame = probe(buttons, max(2 * cap, len(pending["trail"]) + 4), pins)
            stats["retries"] += 1
        return frame

    def full():
        return stats["verified"] >= verify_limit or stats["passed"] >= top

    def verify(buttons):
        key = _key(buttons)
        if key in checked or full():
            return
        checked.add(key)
        frame = probe(buttons, verify_cap, cold=True)
        stats["verified"] += 1
        statuses = {r["status"] for r in frame["rows"]}
        if "menu" in statuses and "win" not in statuses and statuses.isdisjoint(_UNRESOLVED):
            return  # Unfinished fixed prefix, not a failed completion.
        q = price(frame, target, condition)
        stats["passed"] += int(q["status"] == "pass")
        axes.append(dict(buttons=buttons, price=q, windows=frame["windows"], stats=frame["stats"]))

    root = explore([])
    for view in root["views"]:
        _observe(scales, view)
    if not _menus(root) or not depth or any(r["status"] == "win" for r in root["rows"]):
        verify([])
    frontier = [_Prefix([], root, -1, 0, {})]
    for d in range(1, depth + 1):
        if full() or not frontier:
            break
        children = []
        for parent in frontier:
            if policy is not None:
                tried = set()
                parents[_key(parent.buttons)] = parent.frame, tried
            for index, (button, row) in enumerate(_options(parent.frame)):
                if full():
                    break
                if policy is not None:
                    tried.add(_key(button))
                stats["expanded"] += 1
                stats["depth_reached"] = d
                opening = index if d == 1 else parent.opening
                buttons = parent.buttons + [button]
                pins = _pins(parent.frame, row) if focus else []
                frame = explore(buttons, pins)
                if any(r["status"] == "win" for r in frame["rows"]):
                    verify(buttons)
                menus = _menus(frame)
                if not menus:
                    fallback.setdefault(opening, (float("-inf"), buttons))
                    continue
                view = frame["views"][max(menus, key=lambda r: r["w"])["view"]]
                _observe(scales, view)
                if all(frame["views"][r["view"]]["av"] > target["av"] for r in menus):
                    # Exploration cutoff only: unseen or pinned-out paths might still win.
                    stats["late"] += 1
                    fallback.setdefault(opening, (float("-inf"), buttons))
                    continue
                waits = parent.waits + int(button["step"]["command"] == "Wait")
                children.append(_Prefix(buttons, frame, opening, waits, view))
        for child in children:
            child.rank(scales, target["av"])
            if child.opening not in fallback or child.score > fallback[child.opening][0]:
                fallback[child.opening] = child.score, child.buttons
        frontier = _trim(children, width, rng)
    if not axes:
        for _, buttons in sorted(fallback.values(), key=lambda x: x[0], reverse=True):
            verify(buttons)
    axes.sort(key=_rank)
    report = dict(config=config, target=target, condition=condition, axes=axes[:top], stats=stats)
    if policy is not None:
        report["accepted"] = {}
        stats["training_menu_sizes"] = []
        if axes and axes[0]["buttons"] and axes[0]["price"]["status"] == "pass" and not axes[0]["price"]["has_unknown"]:
            buttons, q = axes[0]["buttons"], axes[0]["price"]
            samples = []
            for i, button in enumerate(buttons):
                prefix = buttons[:i]
                frame, tried = parents[_key(prefix)]
                # Keep policy menu order; early stopping leaves untried siblings outside the loss.
                actions = [{"button": b} for b in _buttons(frame) if _key(b) in tried]
                pi = [.5 / len(actions)] * len(actions)
                pi[actions.index({"button": button})] += .5
                encoded = policy.encode(config, target, prefix, frame, actions, [])
                samples.append((encoded, pi, q["low"], q["av"]))
                stats["training_menu_sizes"].append(len(actions))
            digest = sha256(json.dumps(buttons, sort_keys=True, allow_nan=False).encode()).hexdigest()
            report["accepted"][digest] = samples
    stats["seconds"] = perf_counter() - start
    return report


def main(argv=None):
    parser = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.ArgumentDefaultsHelpFormatter)
    parser.add_argument("config", type=Path, help="BattleInput JSON")
    parser.add_argument("--out", type=Path, required=True, help="新目录，拒绝覆盖")
    parser.add_argument("--alpha", type=axis.target_number, default=axis.DEFAULT_TARGET["alpha"], help="联合概率下限 (0, 1]")
    parser.add_argument("--av", type=axis.target_number, default=axis.DEFAULT_TARGET["av"], help="总 AV 上限")
    parser.add_argument("--cycles", type=axis.natural, default=axis.DEFAULT_TARGET["cycles"], help="原生总耗轮上限")
    parser.add_argument("--condition", type=Path, help="硬条件 JSON，以原分母计联合成功")
    parser.add_argument("--width", type=axis.natural, default=14, help="每层最多保留的前缀数")
    parser.add_argument("--depth", type=axis.natural, default=24, help="最多按键数")
    parser.add_argument("--cap", type=axis.natural, default=12, help="热探初始分裂预算；路径回放和一次重试可增加")
    parser.add_argument("--verify-cap", type=axis.natural, default=512, help="每串冷验分裂上限")
    parser.add_argument("--verify-limit", type=axis.natural, default=16, help="总冷验串数上限")
    parser.add_argument("--top", type=axis.natural, default=1, help="最多输出的候选数，达标串满额即停")
    parser.add_argument("--seed", type=axis.natural, default=480, help="同分前缀的探索种子")
    parser.add_argument("--no-focus", action="store_true", help="不锁定探索路径；冷验始终无锁")
    parser.add_argument("--exe", type=Path)
    parser.add_argument("--data", type=Path)
    args = parser.parse_args(argv)
    try:
        if args.out.exists():
            raise FileExistsError(f"拒绝覆盖已有路径：{args.out}")
        if min(args.width, args.top, args.verify_limit) < 1:
            raise ValueError("--width、--top 和 --verify-limit 必须为正整数")
        config = axis.read_json(args.config)
        target, condition = axis.requirements(args, None)
        with Kernel(exe=args.exe, data=args.data) as kernel:
            report = solve(kernel, config, target, condition=condition, width=args.width, depth=args.depth,
                           cap=args.cap, verify_cap=args.verify_cap, verify_limit=args.verify_limit,
                           top=args.top, seed=args.seed, focus=not args.no_focus)
        text = render(report)
        payload = json.dumps(report, ensure_ascii=False, allow_nan=False, indent=2)
        args.out.mkdir(parents=True, exist_ok=False)
        for suffix, data in (("json", payload + "\n"), ("md", text)):
            path = args.out / f"report.{suffix}"
            with path.open("x", encoding="utf-8", newline="\n") as file:
                file.write(data)
            print(path)
    except (OSError, ValueError, OverflowError, RuntimeError) as exc:
        parser.error(str(exc))


if __name__ == "__main__":
    main()
