"""Model-free one-step exploration: try every current button, then cold-price the fixed string."""

import argparse
from collections import Counter, defaultdict
from hashlib import sha256
import json
import math
from pathlib import Path
import random
from time import perf_counter

from pricing import price
from search import _buttons, _rank, _UNRESOLVED


def _digest(buttons):
    return sha256(json.dumps(buttons, sort_keys=True, allow_nan=False).encode()).hexdigest()


def _state(frame, maxima):
    mass = Counter()
    visible = Counter()
    for row in frame["rows"]:
        mass[row["status"]] += row["w"]
        if row["status"] == "menu":
            visible[row["view"]] += row["w"]
    states = []
    for index, weight in visible.items():
        view = frame["views"][index]
        wave = view["anchor"]["wave"]
        enemies = [u for u in view["units"] if u["is_enemy"]]
        allies = [u for u in view["units"] if not u["is_enemy"]]
        hp, toughness, count = maxima[wave]
        maxima[wave] = (max(hp, sum(u["max_hp"] for u in enemies)),
                        max(toughness, sum(u["max_toughness"] or 0 for u in enemies)),
                        max(count, len(enemies)))
        states.append((weight, wave, view["av"], sum(u["hp"] for u in enemies),
                       sum(u["toughness"] or 0 for u in enemies), len(enemies), view["bp"],
                       sum((u["energy"] or 0) / (u["max_energy"] or 1) for u in allies),
                       min((u["remaining_av"] for u in allies if u["remaining_av"] is not None), default=0)))
    return states, mass


def _score(states, mass, maxima, clock, target, time_cost, energy_weight):
    # Relative progress ranks probes only. It is never a probability or a value label.
    if mass["win"]:
        return 10 + mass["win"]
    if not states or not mass["menu"]:
        return -10
    value = 0.
    for w, wave, av, hp, toughness, count, bp, energy, next_av in states:
        max_hp, max_toughness, max_count = maxima[wave]
        progress = wave - .78 * hp / max_hp - .12 * toughness / max_toughness - .1 * count / max_count
        value += w * (progress - time_cost * (av - clock) / max(1, target["av"])
                      + energy_weight * energy + .004 * bp - .001 * next_av)
    return value / mass["menu"] - .4 * mass["illegal"] - .35 * mass["loss"] - .2 * mass["unknown"]


def _reinforced(scores, selected):
    # Only tested buttons compete. Unscored STOP and focus actions get no gradient.
    weights = [math.exp(10 * (s - scores[selected])) for s in scores]
    total = math.fsum(weights)
    return [.5 * (w / total + (i == selected)) for i, w in enumerate(weights)]


def explore(kernel, config, target, *, attempts=3, depth=32, cap=12, verify_cap=512, seed=0, policy=None):
    """Return a normal report; if encoding for training, keep only complete selected passing paths."""
    if any(type(n) is not int or n < 0 for n in (attempts, depth, cap, verify_cap, seed)) or not attempts:
        raise ValueError("invalid lookahead budget")
    if not (0 < target["alpha"] <= 1 and 0 <= target["av"] < math.inf
            and type(target["cycles"]) is int and target["cycles"] >= 0):
        raise ValueError("invalid target")
    start = perf_counter()
    rng = random.Random(seed)
    stats = dict(method="lookahead", seed=seed, attempts=attempts, cap=cap, depth=depth,
                 verify_cap=verify_cap, probes=0, verified=0, chances=0, trials=[])
    coverage = Counter()
    checked = {}
    accepted = {}

    def probe(buttons, budget, cold=False):
        frame = kernel.probe(buttons, cap=budget, cold=cold, detail=True, focus=[])
        stats["probes"] += 1
        stats["verified"] += int(cold)
        stats["chances"] += frame["stats"]["chances"]
        return frame

    def verify(buttons):
        key = _digest(buttons)
        if key not in checked:
            frame = probe(buttons, verify_cap, cold=True)
            statuses = {r["status"] for r in frame["rows"]}
            if "menu" in statuses and "win" not in statuses and statuses.isdisjoint(_UNRESOLVED):
                checked[key] = None
            else:
                checked[key] = dict(buttons=buttons, price=price(frame, target), prediction=None,
                                    windows=frame["windows"], stats=frame["stats"])
        return key, checked[key]

    def inspect(buttons):
        budget = cap
        while True:
            frame = probe(buttons, budget)
            states, mass = _state(frame, maxima)
            if states or "win" in mass or "budget" not in mass or budget >= min(cap * 4, verify_cap):
                break
            budget = min(2 * budget, verify_cap)
        if "win" in mass:
            verify(buttons)
        return frame, states, mass

    for attempt in range(attempts):
        kernel.load(config)
        trial_seed = rng.randrange(2**31)
        noise = random.Random(trial_seed)
        variant = (seed + attempt) % 24
        time_cost = (.2, 1., .65, .4)[variant % 4]
        energy_weight = (-.03, 0., .03)[variant // 4 % 3]
        jitter = (0., .04, .1, .2)[variant // 2 % 4]
        maxima = defaultdict(lambda: (1., 1., 1))
        buttons, path = [], []
        frame, states, mass = inspect(buttons)
        stop = "depth"
        for step in range(depth):
            choices = _buttons(frame)
            if not choices or "win" in mass:
                stop = "boundary"
                break
            clock = min(v[2] for v in states)
            if clock > target["av"]:
                # Unseen histories may still be on time; only stop this rollout, never infer failure.
                stop = "visible_over_time"
                break
            children = [inspect(buttons + [b]) for b in choices]
            scores = []
            for b, (_, views, weights) in zip(choices, children):
                value = _score(views, weights, maxima, clock, target, time_cost, energy_weight)
                if step < 6:
                    value += .07 / (1 + coverage[_digest(buttons + [b])])
                scores.append(value + noise.gauss(0, jitter))
            chosen = max(range(len(scores)), key=scores.__getitem__)
            if policy is not None:
                actions = [{"button": b} for b in choices]
                encoded = policy.encode(config, target, buttons, frame, actions, [])
                path.append((encoded, _reinforced(scores, chosen)))
            buttons = buttons + [choices[chosen]]
            coverage[_digest(buttons)] += 1
            frame, states, mass = children[chosen]
        key, axis = verify(buttons)
        q = axis["price"] if axis else {"status": "no_axis"}
        stats["trials"].append(dict(seed=trial_seed, buttons_sha256=key, buttons=len(buttons), stop=stop,
                                    status=q["status"], low=q.get("low"), high=q.get("high"), av=q.get("av"),
                                    unknown_by_status=q.get("unknown_by_status")))
        if path and q["status"] == "pass" and not q["has_unknown"] and key not in accepted:
            accepted[key] = [(encoded, pi, q["low"], q["av"]) for encoded, pi in path]
    stats["seconds"] = perf_counter() - start
    axes = sorted((axis for axis in checked.values() if axis), key=_rank)
    report = dict(config=config, target=target, condition=None, axes=axes, stats=stats)
    if policy is not None:
        report["accepted"] = accepted
    return report


def main(argv=None):
    from axis import natural, read_json, requirements, target_number
    from display import render
    from engine import Kernel

    cli = argparse.ArgumentParser(description=__doc__)
    cli.add_argument("config", type=Path)
    cli.add_argument("--out", required=True, type=Path)
    cli.add_argument("--exe", type=Path)
    cli.add_argument("--data", type=Path)
    cli.add_argument("--alpha", type=target_number)
    cli.add_argument("--av", type=target_number)
    cli.add_argument("--cycles", type=natural)
    cli.set_defaults(condition=None)
    cli.add_argument("--seed", type=natural, default=0)
    cli.add_argument("--attempts", type=natural, default=3)
    cli.add_argument("--depth", type=natural, default=32)
    cli.add_argument("--cap", type=natural, default=12)
    cli.add_argument("--verify-cap", type=natural, default=512)
    args = cli.parse_args(argv)
    if args.out.exists() or not args.attempts:
        cli.error("a new output directory and positive attempt count are required")
    try:
        config = read_json(args.config)
        target, _ = requirements(args, None)
        with Kernel(exe=args.exe, data=args.data) as kernel:
            report = explore(kernel, config, target, attempts=args.attempts, depth=args.depth,
                             cap=args.cap, verify_cap=args.verify_cap, seed=args.seed)
        payload = json.dumps(report, ensure_ascii=False, allow_nan=False, indent=2)
        markdown = render(report)
        args.out.mkdir(parents=True, exist_ok=False)
        for name, content in (("report.json", payload + "\n"), ("report.md", markdown)):
            with (args.out / name).open("x", encoding="utf-8") as out:
                out.write(content)
            print(args.out / name)
    except (OSError, ValueError, OverflowError, RuntimeError) as e:
        cli.error(str(e))


if __name__ == "__main__":
    main()
