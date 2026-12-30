"""Compare fixed-axis policies on identical tasks. Blind runs always include the entire held-out set."""

import argparse
from collections import Counter
from hashlib import file_digest, sha256
import json
import os
from pathlib import Path
from statistics import fmean, median
import subprocess
from time import perf_counter

from axis import check_buttons, natural, read_json
from dataset import load_split
from engine import Kernel, _EXE

_ROOT = Path(__file__).resolve().parents[2]


def arguments(argv=None):
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--model", type=Path, required=True, help="frozen NumPy policy (.npz)")
    parser.add_argument("--initial", type=Path, required=True, help="initial untrained NumPy policy (.npz)")
    parser.add_argument("--out", type=Path, required=True, help="new output directory")
    parser.add_argument("--split", choices=("train", "dev", "blind"), default="dev", help="blind = test + holdout")
    parser.add_argument("--task", action="append", help="restrict a train/dev smoke test; repeatable")
    parser.add_argument("--simulations", type=natural, default=16)
    parser.add_argument("--depth", type=natural, default=32)
    parser.add_argument("--cap", type=natural, default=32)
    parser.add_argument("--verify-cap", type=natural, default=512)
    parser.add_argument("--top", type=natural, default=3)
    parser.add_argument("--focus-limit", type=natural, default=2)
    parser.add_argument("--seed", type=natural, default=480)
    parser.add_argument("--exe", type=Path, default=_EXE)
    parser.add_argument("--data", type=Path, default=_ROOT / "target/tbg-480")
    args = parser.parse_args(argv)
    if args.out.exists():
        parser.error(f"output already exists: {args.out}")
    if any(p.suffix.lower() != ".npz" for p in (args.model, args.initial)):
        parser.error("--model and --initial require NumPy .npz checkpoints")
    if args.task and args.split == "blind":
        parser.error("--task is restricted to train/dev")
    if not all((args.top, args.simulations, args.depth, args.focus_limit)):
        parser.error("top, simulations, depth and focus-limit must be positive for comparisons")
    return args


def _tasks(args):
    tasks = load_split("test") + load_split("holdout") if args.split == "blind" else load_split(args.split)
    if args.task:
        tasks = [t for t in tasks if t["name"] in args.task]
        if len(tasks) != len(args.task):
            raise ValueError(f"unknown or duplicate {args.split} task: {args.task}")
    return tasks


def _digest(value):
    return sha256(json.dumps(value, sort_keys=True, allow_nan=False).encode()).hexdigest()


def _write(path, value):
    with path.open("x", encoding="utf-8", newline="\n") as file:
        json.dump(value, file, ensure_ascii=False, allow_nan=False, indent=2)
        file.write("\n")


def _manifest(args, tasks):
    revision = None
    if (args.data / ".git").exists():
        revision = subprocess.check_output(["git", "-C", args.data, "rev-parse", "HEAD"], text=True).strip()
    hashes = {}
    for key in ("model", "initial", "exe"):
        with getattr(args, key).open("rb") as file:
            hashes[key] = file_digest(file, "sha256").hexdigest()
    return {
        "args": {k: str(v) if isinstance(v, Path) else v for k, v in vars(args).items()},
        "sha256": hashes,
        "data_revision": revision,
        "tasks_sha256": _digest(tasks),
        "tasks": [{**{k: v for k, v in t.items() if k != "config"}, "config_sha256": _digest(t["config"])}
                  for t in tasks],
    }


def _recheck(kernel, report, cap):
    """Load afresh and recompute each retained string, with no tree, locks or cached prefix."""
    from pricing import price

    checked = []
    if report["axes"]:
        kernel.load(report["config"])
    for axis in report["axes"]:
        buttons = check_buttons(axis["buttons"])
        frame = kernel.probe(buttons, cap=cap, detail=True, cold=True)
        q = price(frame, report["target"], report["condition"])
        if q != axis["price"] or frame.get("windows") != axis.get("windows"):
            raise RuntimeError(f"independent cold verification mismatch at axis {len(checked) + 1}")
        histories = Counter(row["status"] for row in frame["rows"])
        checked.append({"buttons_sha256": _digest(buttons), "price": q, "stats": frame["stats"],
                        "history_counts": histories})
    return checked


def _outcome(axes, *, unresolved=False):
    first = axes[0] if axes else None
    passed = [a for a in axes if a["price"]["status"] == "pass"]
    exact = {_digest(a["buttons"]) for a in passed}
    visible = {_digest([(b["step"]["command"], b["binding"]) for b in a["buttons"]]) for a in passed}
    statuses = {a["price"]["status"] for a in axes}
    best = next((s for s in ("pass", "unknown", "fail") if s in statuses), "no_axis")
    q = first["price"] if first else None
    pred = first.get("prediction") if first else None
    p_error = av_error = None
    # A partial bound is not a probability label or an exact first arrival time.
    if pred is not None and not unresolved and not q.get("has_unknown", q["unknown"]) and q["low"] == q["high"]:
        p_error = abs(pred["p"] - q["low"])
        if q["status"] == "pass":
            av_error = abs(pred["av"] - q["av"])
    return {
        "first": q["status"] if first else "no_axis", "any": best,
        "first_buttons": len(first["buttons"]) if first else None,
        "first_low": q["low"] if first else None, "first_high": q["high"] if first else None,
        "qualified_axes": len(exact), "qualified_inputs": len(visible),
        "earliest_certified_av": min((a["price"]["av"] for a in passed), default=None),
        "p_abs_error": p_error, "av_abs_error": av_error,
    }


def _trial(args, kernel, task, arm, policy, simulations, focus_limit):
    from search import solve

    folder = args.out / task["name"] / arm
    folder.mkdir(parents=True)
    start = perf_counter()
    report = solve(kernel, task["config"], task["target"], policy, simulations=simulations,
                   focus_limit=focus_limit, depth=args.depth, cap=args.cap, verify_cap=args.verify_cap,
                   seed=args.seed, top=args.top)
    elapsed = perf_counter() - start
    if report["target"] != task["target"] or report["config"] != task["config"] or report["condition"] is not None:
        raise RuntimeError("search changed the evaluation input")
    _write(folder / "report.json", report)
    report = read_json(folder / "report.json")
    start = perf_counter()
    verified = _recheck(kernel, report, args.verify_cap)
    audit_seconds = perf_counter() - start
    _write(folder / "audit.json", verified)
    stats = report["stats"]
    pending = {"unknown", "budget", "off_focus"}
    unresolved = bool(verified and pending.intersection(verified[0]["history_counts"]))
    return {
        "task": task["name"], "split": task["split"], "target": task["target"], "arm": arm,
        "seconds": elapsed, "audit_seconds": audit_seconds,
        "audit_chances": sum(axis["stats"]["chances"] for axis in verified),
        **{k: stats[k] for k in ("probes", "verified", "chances", "focus_offered", "focus_visits", "focus_chosen")},
        **_outcome(report["axes"], unresolved=unresolved),
    }


def _aggregate(rows):
    result = {"n": len(rows), "median_seconds": median(r["seconds"] for r in rows)}
    for key in ("first", "any"):
        counts = Counter(r[key] for r in rows)
        result[key] = {s: counts[s] for s in ("pass", "unknown", "fail", "no_axis")}
    # Count distinct strings within each task; the same command on two builds is two trials.
    for key in ("qualified_axes", "qualified_inputs", "seconds", "chances", "probes", "verified",
                "focus_offered", "focus_visits", "focus_chosen", "audit_seconds", "audit_chances"):
        result[key] = sum(r[key] for r in rows)
    for key, metric in (("p_abs_error", "p_mae"), ("av_abs_error", "av_mae"),
                        ("earliest_certified_av", "mean_earliest_certified_av")):
        values = [r[key] for r in rows if r[key] is not None]
        result[metric] = fmean(values) if values else None
        result[metric + "_n"] = len(values)
    return result


def summarize(rows):
    groups = {}
    for r in rows:
        target = r["target"]
        if target["av"] == 56:
            names = [f"silver_56_{int(target['alpha'] * 100)}"]
        else:
            names = ["main", r["split"]] if r["split"] in ("test", "holdout") else ["main"]
        for name in names:
            groups.setdefault(name, {}).setdefault(r["arm"], []).append(r)
    return {name: {arm: _aggregate(trials) for arm, trials in group.items()} for name, group in groups.items()}


def main(argv=None):
    args = arguments(argv)
    tasks = _tasks(args)
    for key in ("OMP_NUM_THREADS", "MKL_NUM_THREADS", "OPENBLAS_NUM_THREADS"):
        os.environ[key] = "1"
    from model import Policy

    start = perf_counter()
    manifest = _manifest(args, tasks)
    initial, model = Policy.load(args.initial), Policy.load(args.model)
    arms = (("initial_greedy", initial, 0, args.focus_limit), ("greedy", model, 0, args.focus_limit),
            ("uniform", None, args.simulations, args.focus_limit),
            ("search", model, args.simulations, args.focus_limit), ("no_focus", model, args.simulations, 0))
    args.out.mkdir(parents=True)
    _write(args.out / "run.json", manifest)
    rows = []
    with Kernel(exe=args.exe, data=args.data) as kernel:
        # Do not charge the one-time data index load only to the initial greedy policy.
        kernel.load(tasks[0]["config"])
        for task in tasks:
            for arm in arms:
                row = _trial(args, kernel, task, *arm)
                rows.append(row)
                print(row["task"], row["arm"], row["first"], f"{row['seconds']:.3f}s", flush=True)
    _write(args.out / "summary.json", {"wall_seconds": perf_counter() - start, "groups": summarize(rows), "trials": rows})


if __name__ == "__main__":
    main()
