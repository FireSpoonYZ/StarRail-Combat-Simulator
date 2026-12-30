"""Population search on the small policy's weights, using only fresh full battles for fitness."""
import argparse
import concurrent.futures
import json
import statistics
import subprocess
from pathlib import Path

import numpy as np


def load(path):
    layers = json.loads(path.read_text(encoding="utf-8"))["layers"]
    return [(np.asarray(m["weight"], np.float32), np.asarray(m["bias"], np.float32))
            for m in layers]


def save(path, net):
    layers = [{"weight": w.tolist(), "bias": b.tolist()} for w, b in net]
    path.write_text(json.dumps({"version": 1, "layers": layers}, separators=(",", ":"), allow_nan=False),
                    encoding="utf-8")


def cost(row):
    # This is a training objective, not a game score or a probability.
    if row["status"] == "loss":
        return 800 + 40 * (3 - row["phase"] + row["remaining"])
    if row["status"] != "win":
        return 1000.
    return row["av"] + 80 * row["cycles"] + (0 if row["hard"] else 200)


def evaluate(binary, path, seed, n):
    command = [binary, "--policy", str(path), "--seed", str(seed), "--count", str(n), "--jobs", "3"]
    result = subprocess.run(command, capture_output=True, timeout=max(45, n))
    if result.returncode:
        raise RuntimeError(result.stderr.decode(errors="replace"))
    rows = sorted(map(json.loads, result.stdout.splitlines()), key=lambda r: r["seed"])
    if [r["seed"] for r in rows] != list(range(seed, seed + n)):
        raise ValueError(f"{path}: incomplete training batch")
    wins = [r for r in rows if r["status"] == "win"]
    return {
        "cost": round(statistics.mean(map(cost, rows)), 4),
        "wins": len(wins),
        "one_or_less": sum(r["cycles"] <= 1 for r in wins),
        "av": round(statistics.mean(r["av"] for r in wins), 3) if wins else None,
        "unknown": sum(r["status"] == "unknown" for r in rows),
    }


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("parents", type=Path, nargs="*", help="no parent: start from random weights")
    parser.add_argument("--binary", default="target/release/examples/peak_policy")
    parser.add_argument("--work", type=Path, required=True)
    parser.add_argument("--rounds", type=int, default=12)
    parser.add_argument("--seeds", type=int, default=12)
    parser.add_argument("--start", type=int, default=100001)
    parser.add_argument("--population", type=int, default=12)
    parser.add_argument("--rng", type=int, default=480)
    args = parser.parse_args()
    if args.rounds < 1 or args.seeds < 1 or args.population <= max(2, len(args.parents)):
        parser.error("need positive rounds, seeds and space for offspring")
    args.work.mkdir(exist_ok=True, parents=True)
    parents = list(map(load, args.parents))
    rng = np.random.default_rng(args.rng)
    if not parents:
        for _ in range(args.population):
            parents.append([(rng.standard_normal((b, a), dtype=np.float32) * np.float32((2 / a) ** .5),
                             np.zeros(b, dtype=np.float32)) for a, b in [(140, 64), (64, 32), (32, 1)]])
    with concurrent.futures.ThreadPoolExecutor(max_workers=3) as pool:
        for i in range(args.rounds):
            start = args.start + i * args.seeds
            population = parents.copy()
            while len(population) < args.population:
                base = parents[len(population) % len(parents)]
                sigma = rng.choice([.013, .025, .04, .06, .08])
                child = [(w + rng.standard_normal(w.shape, dtype=np.float32) * np.float32(sigma),
                          b + rng.standard_normal(b.shape, dtype=np.float32) * np.float32(sigma))
                         for w, b in base]
                population.append(child)
            paths = [args.work / f"candidate-{j}.json" for j in range(len(population))]
            for path, net in zip(paths, population):
                save(path, net)
            scores = list(pool.map(lambda p: evaluate(args.binary, p, start, args.seeds), paths))
            ranking = sorted(range(len(scores)), key=lambda j: scores[j]["cost"])
            parents = [population[j] for j in ranking[:2]]
            save(args.work / f"round-{i + 1}.json", parents[0])
            log = {"round": i + 1, "first_seed": start, "selected": ranking[:2], "scores": scores}
            (args.work / f"round-{i + 1}.log").write_text(json.dumps(log), encoding="utf-8")
            print(i + 1, start, ranking[:2], scores[ranking[0]], flush=True)


if __name__ == "__main__":
    main()
