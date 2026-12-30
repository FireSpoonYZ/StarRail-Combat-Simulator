"""Train on autonomous fixed-string searches; promote on untuned, greedy dev runs."""

import argparse
from collections import Counter, deque
from hashlib import sha256
import json
import math
import os
from pathlib import Path
import random
from statistics import fmean
from time import perf_counter


def arguments(argv=None):
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--out", required=True, type=Path, help="new run directory")
    parser.add_argument("--resume", type=Path, help="own self-play checkpoint; start a fresh replay buffer")
    parser.add_argument("--device", choices=["cpu"], default="cpu", help="NumPy CPU policy, .npz checkpoints")
    parser.add_argument("--exe")
    parser.add_argument("--data")
    parser.add_argument("--seed", type=int, default=480)
    parser.add_argument("--rounds", type=int, default=20, help="passes over all train tasks")
    parser.add_argument("--dev-every", type=int, default=1)
    parser.add_argument("--simulations", type=int, default=5, help="per search root; dev always uses zero")
    parser.add_argument("--depth", type=int, default=32)
    parser.add_argument("--cap", type=int, default=8)
    parser.add_argument("--verify-cap", type=int, default=128)
    parser.add_argument("--focus-limit", type=int, default=2)
    exploration = parser.add_mutually_exclusive_group()
    exploration.add_argument("--explore-attempts", type=int, default=0,
                             help="extra one-step rollouts per train configuration without a complete pass")
    exploration.add_argument("--beam-explore", action="store_true",
                             help="after round one, try one unlocked 14-wide, 24-step beam per missing configuration")
    parser.add_argument("--updates", type=int, default=4, help="replay updates per self-play episode")
    parser.add_argument("--batch", type=int, default=64)
    parser.add_argument("--replay", type=int, default=4096, help="maximum number of stored decisions")
    args = parser.parse_args(argv)
    allow_zero = {"cap", "verify_cap", "focus_limit", "seed", "explore_attempts"}
    for key, value in vars(args).items():
        if type(value) is int and value < (0 if key in allow_zero else 1):
            parser.error(f"invalid --{key.replace('_', '-')}: {value}")
    if args.out.exists():
        parser.error(f"output already exists: {args.out}")
    return args


def outcome(report):
    if not report["axes"]:
        return {"status": "no_axis"}
    axis = report["axes"][0]
    price = axis["price"]
    commands = [button["step"]["command"] for button in axis["buttons"]]
    return {
        **{key: price[key] for key in ("status", "low", "high", "unknown", "has_unknown", "unknown_by_status", "av")},
        "buttons_sha256": sha256(json.dumps(axis["buttons"], sort_keys=True, allow_nan=False).encode()).hexdigest(),
        "first_win_av": min((t["av"] for t in price["times"] if t["mass"] > 0), default=None),
        "buttons": len(commands),
        "commands": Counter(cmd if isinstance(cmd, str) else "Cast" for cmd in commands),
        "prediction": axis.get("prediction"),
    }


def score(rows):
    # Missing axes contribute no certified mass, never a fabricated zero training label.
    passed = [r for r in rows if r["status"] == "pass"]
    return len(passed), math.fsum(r["low"] for r in rows if "low" in r), -math.fsum(r["av"] for r in passed)


def _mix(batch, winners, rng):
    limit = len(batch) // 4
    extra = []
    for path in rng.sample(winners, min(limit, len(winners))):
        extra.extend(rng.sample(path, min(3, len(path), limit - len(extra))))
        if len(extra) == limit:
            break
    batch[:len(extra)] = extra
    return len(extra)


def learn(policy, samples, replay, rng, args, *, winners=(), mix_rng=None):
    # Forced decisions with no resolved value have zero gradient on every head.
    usable = [s for s in samples if len(s[1]) > 1 or s[2] is not None or s[3] is not None]
    replay.extend(usable)
    losses = []
    draws = 0
    if usable:
        for _ in range(args.updates):
            batch = rng.sample(replay, min(args.batch, len(replay)))
            if winners:
                draws += _mix(batch, winners, mix_rng)
            losses.append(policy.update(batch))
    entropy = [-math.fsum(p * math.log(p) for p in pi if p > 0) / math.log(len(pi))
               for _, pi, _, _ in samples if len(pi) > 1]
    return {
        "samples": len(samples), "usable": len(usable), "choices": len(entropy),
        "replay": len(replay), "updates": len(losses), "exploration_draws": draws,
        "selected_p": samples[0][2] if samples else None,
        "selected_av": samples[0][3] if samples else None,
        "p_labels": sum(p is not None for _, _, p, _ in samples),
        "positive_labels": sum(p is not None and p > 0 for _, _, p, _ in samples),
        "av_labels": sum(av is not None for _, _, _, av in samples),
        "pi_entropy": fmean(entropy) if entropy else None,
        "loss": {key: fmean(float(v[key]) for v in losses if key in v) for key in sorted(set().union(*losses))},
    }


def train(args, kernel, policy, records):
    from dataset import load_split
    from search import solve

    training, dev = load_split("train"), load_split("dev")
    if not training or not dev:
        raise ValueError("both train and dev tasks are required")
    rng = random.Random(args.seed)
    replay = deque(maxlen=args.replay)
    explore_rng = random.Random(f"explore/{args.seed}")
    mix_rng = random.Random(f"mix/{args.seed}")
    # Each configuration gets its first manifest target, not extra slots for alternate thresholds.
    pending = {}
    if args.explore_attempts or args.beam_explore:
        for task in training:
            pending.setdefault(task["path"], task)
    winners = []
    start = perf_counter()

    def emit(kind, **fields):
        entry = dict(kind=kind, elapsed=perf_counter() - start, **fields)
        print(json.dumps(entry, ensure_ascii=False, allow_nan=False), file=records, flush=True)
        if kind == "validation":
            print(json.dumps(entry), flush=True)

    def save(name):
        temporary = args.out / f"{name}.tmp"
        policy.save(temporary)
        temporary.replace(args.out / f"{name}.npz")

    def play(task, epoch, self_play, seed):
        begin = perf_counter()
        report = solve(kernel, task["config"], task["target"], policy, seed=seed, train=self_play,
                       simulations=args.simulations if self_play else 0, depth=args.depth, cap=args.cap,
                       verify_cap=args.verify_cap, focus_limit=args.focus_limit, top=1)
        searched = perf_counter()
        row = outcome(report)
        if self_play:
            row.update(learn(policy, report["samples"], replay, rng, args, winners=winners, mix_rng=mix_rng))
            if pending and row["selected_av"] is not None:
                pending.pop(task["path"], None)
        emit("episode", round=epoch, task=task["name"], split=task["split"], seed=seed,
             search_s=searched - begin, update_s=perf_counter() - searched, stats=report["stats"], **row)
        return row

    def explore_missing(epoch):
        if args.beam_explore:
            from beam import solve as explore
            budget = dict(focus=False, width=14, depth=24, top=1, verify_limit=16)
        else:
            from lookahead import explore
            budget = dict(attempts=args.explore_attempts, depth=args.depth)

        for path, task in list(pending.items()):
            seed = explore_rng.randrange(2**31)
            report = explore(kernel, task["config"], task["target"], policy=policy, seed=seed,
                             cap=args.cap, verify_cap=args.verify_cap, **budget)
            accepted = []
            for axis in report["axes"]:
                buttons = axis["buttons"]
                digest = sha256(json.dumps(buttons, sort_keys=True, allow_nan=False).encode()).hexdigest()
                if digest in report["accepted"]:
                    samples = report["accepted"][digest]
                    winners.append(samples)
                    accepted.append(dict(buttons=buttons, buttons_sha256=digest, samples=len(samples), price=axis["price"]))
            if accepted or args.beam_explore:
                del pending[path]
            extra = {"selected": outcome(report)} if args.beam_explore else {}
            emit("exploration", round=epoch, task=task["name"], split="train", seed=seed,
                 stats=report["stats"], accepted=accepted, **extra)

    tasks = [{k: v for k, v in t.items() if k != "config"} for t in training + dev]
    digest = sha256(json.dumps(training + dev, sort_keys=True).encode()).hexdigest()
    emit("run", args={k: str(v) if isinstance(v, Path) else v for k, v in vars(args).items()},
         tasks=tasks, train_dev_sha256=digest)
    save("initial")
    best = None
    for epoch in range(args.rounds + 1):
        if epoch:
            rng.shuffle(training)
            rows = [play(t, epoch, True, rng.randrange(2**31)) for t in training]
            if not any(row["updates"] for row in rows):
                raise RuntimeError("search returned no usable training samples for an entire round")
            save("last")
            emit("self_play", round=epoch, score=score(rows), counts=Counter(r["status"] for r in rows))
            if pending and epoch < args.rounds:
                explore_missing(epoch)
            if epoch % args.dev_every and epoch != args.rounds:
                continue
        rows = [play(t, epoch, False, args.seed + i) for i, t in enumerate(dev)]
        current = score(rows)
        # Keep the latest exact tie. A fresh, untrained round zero is only a control.
        promote = (epoch > 0 or args.resume is not None) and (best is None or current >= best)
        if promote:
            save("best")
            best = current
        emit("validation", round=epoch, score=current, counts=Counter(r["status"] for r in rows),
             promoted=promote, best=best)


def main(argv=None):
    args = arguments(argv)
    for variable in ("OMP_NUM_THREADS", "MKL_NUM_THREADS", "OPENBLAS_NUM_THREADS"):
        os.environ[variable] = "1"
    from engine import Kernel
    from model import Policy

    if args.resume:
        policy = Policy.load(args.resume, device=args.device, resume=True)
    else:
        policy = Policy(device=args.device, seed=args.seed)
    args.out.mkdir(parents=True, exist_ok=False)
    with (args.out / "events.jsonl").open("x", encoding="utf-8") as log, Kernel(exe=args.exe, data=args.data) as kernel:
        train(args, kernel, policy, log)


if __name__ == "__main__":
    main()
