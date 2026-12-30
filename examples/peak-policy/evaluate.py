"""Paired, deterministic demo evaluation. Seed counts measure policy behavior, not fixed-axis odds."""
import argparse
import collections
import json
import statistics
import subprocess
from pathlib import Path

HERE = Path(__file__).resolve().parent


def summarize(rows):
    wins = [r for r in rows if r["status"] == "win"]
    av = [r["av"] for r in wins]
    return {
        "runs": len(rows),
        "wins": len(wins),
        "hard": sum(r["hard"] is True for r in wins),
        "cycles": dict(sorted(collections.Counter(r["cycles"] for r in wins).items())),
        "other": dict(sorted(collections.Counter(r["status"] for r in rows if r["status"] != "win").items())),
        "median_win_av": round(statistics.median(av), 3) if av else None,
        "fastest": min(wins, key=lambda r: (r["cycles"], r["av"]), default=None),
    }


def rank(r):
    if r["status"] == "win":
        return (0, not r["hard"], -r["phase"], r["cycles"], r["av"], r["inputs"])
    return (1, -r["phase"], r["remaining"])


def evaluate(args, name, policy, trials, temperature):
    flags = ["--seed", str(args.seed), "--count", str(args.count), "--jobs", str(args.jobs),
             "--policy", str(policy), "--tries", str(trials), "--temperature", str(temperature)]
    output = subprocess.check_output([args.binary, *flags], timeout=60 + 2 * args.count * trials)
    rows = sorted(map(json.loads, output.splitlines()), key=lambda r: (r["seed"], r["trial"]))
    keys = [(s, i) for s in range(args.seed, args.seed + args.count) for i in range(trials)]
    if [(r["seed"], r["trial"]) for r in rows] != keys:
        raise ValueError(f"{name}: missing or duplicate results")
    (args.out / f"{name}.jsonl").write_text(
        "".join(json.dumps(r, separators=(",", ":")) + "\n" for r in rows), encoding="utf-8")
    result = {"first": summarize(rows[::trials])}
    if trials > 1:
        result["all"] = summarize(rows)
        result["best"] = summarize([min(rows[i:i + trials], key=rank) for i in range(0, len(rows), trials)])
    print(name, json.dumps(result), flush=True)
    return result


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--binary", default="target/release/examples/peak_policy")
    parser.add_argument("--out", type=Path, default=Path("target/peak-eval"))
    parser.add_argument("--seed", type=int, default=710001)
    parser.add_argument("--count", type=int, default=128)
    parser.add_argument("--jobs", type=int, default=6)
    parser.add_argument("--tries", type=int, default=8)
    parser.add_argument("--original", type=Path, help="optional imitation model from the original 431 inputs")
    args = parser.parse_args()
    if args.count < 1 or args.tries < 1:
        parser.error("count and tries must be positive")
    args.out.mkdir(exist_ok=True, parents=True)
    policies = [
        ("first", "first", 1, 1),
        ("random", "random", args.tries, 1),
        ("scratch", HERE / "scratch.json", args.tries, .017),
        ("linear", HERE / "linear.json", args.tries, .9),
        ("model", HERE / "model.json", args.tries, .9),
        ("stateless", HERE / "stateless.json", args.tries, .9),
        ("original", args.original, 1, 1),
    ]
    report = {"seed": args.seed, "count": args.count, "tries": args.tries}
    for name, policy, trials, temp in policies:
        if policy:
            report[name] = evaluate(args, name, policy, trials, temp)
    (args.out / "summary.json").write_text(json.dumps(report, indent=2) + "\n", encoding="utf-8")


if __name__ == "__main__":
    main()
