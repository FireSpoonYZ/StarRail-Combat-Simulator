"""Independent natural replays, never used to re-rank or train the proposals."""
from collections import Counter, defaultdict
from concurrent.futures import ThreadPoolExecutor
from hashlib import sha256
import argparse
import json
import math
from pathlib import Path
import subprocess
from time import perf_counter

from corpus import DATA, load, parse, records
from judge import BUILD, EXE

REPLAY = BUILD / 'axis_v0_review.exe'
SEEDS = [int.from_bytes(sha256(f'axis-v0-natural-v1/{i}'.encode()).digest()[:8], 'big')
         for i in range(128)]


def load_results(out):
    info = json.loads((out / 'judge.json').read_bytes())
    raw = (out / 'candidates.jsonl').read_bytes()
    assert sha256(raw).hexdigest() == info['candidates_sha256']
    assert sha256(EXE.read_bytes()).hexdigest() == info['engine_sha256']
    candidates = [json.loads(s) for s in raw.splitlines()]
    scores = {}
    for folder in ('scores', 'recheck'):
        for p in (out / folder).glob('*.json'):
            scores[p.stem] = json.loads(p.read_bytes())['rows']
    assert info['unique'] == sum(map(len, scores.values()))
    return candidates, scores


def winner(candidates, scored):
    passed = [s for s in candidates if scored[s]['status'] == 'pass']
    return min(passed, key=lambda s: (scored[s]['av'], -scored[s]['low'], scored[s]['at']),
               default=None)


def summarize(results, target):
    assert len(results) == len(SEEDS)
    times = sorted(r['av'] for r in results if r['status'] == 'win'
                   and sum(r['turns']) <= target['cycles'] and r['av'] <= target['av'])
    counts = Counter(r['status'] for r in results)
    required = math.ceil(target['alpha'] * len(results))
    status = ('pass' if len(times) >= required else
              'unknown' if len(times) + counts['unknown'] >= required else 'below')
    return dict(status=status, counts=counts, successes=len(times), required=required,
                av=times[required - 1] if status == 'pass' else None)


def replay(tasks, batches, directory):
    elapsed = 0
    with subprocess.Popen([str(REPLAY), str(DATA)], stdin=subprocess.PIPE,
                          stdout=subprocess.PIPE, encoding='utf8') as proc:
        for key, plans in batches:
            task = tasks[key]
            request = dict(config=task.config, axes=[p['steps'] for p in plans], seeds=SEEDS)
            start = perf_counter()
            proc.stdin.write(json.dumps(request) + '\n')
            proc.stdin.flush()
            data = {}
            for plan in plans:
                rows = json.loads(proc.stdout.readline())
                stats = summarize(rows, task.target)
                data[plan['tokens']] = dict(summary=stats, rows=rows)
                assert all(0 <= r['at'] <= len(plan['steps']) for r in rows)
            elapsed += perf_counter() - start
            (directory / (key + '.json')).write_text(json.dumps(data), encoding='utf8')
    if proc.returncode:
        raise RuntimeError(f'natural reviewer failed: {proc.returncode}')
    return elapsed


def run(out):
    assert len(set(SEEDS)) == len(SEEDS) and 0 not in SEEDS
    tasks, _, dev = load()
    tasks.update({t.id: t for t in dev})
    candidates, scores = load_results(out)
    review = defaultdict(list)
    for row in candidates:
        key = row['id']
        best = winner(row['candidates'], scores[key])
        if best is not None:
            review[key, best].append(row['group'] + ':' + row['arm'])
    for key, values in scores.items():
        for text, v in values.items():
            if v['status'] == 'unknown':
                review[key, text].append('diagnostic')
    plans = defaultdict(list)
    for (key, text), groups in sorted(review.items()):
        row = scores[key][text]
        assert not any(b['binding'] is not None for b in row['buttons'])
        assert parse(text.split()) == [tasks[key].action(b) for b in row['buttons']]
        steps = [b['step'] for b in row['buttons']]
        plans[key].append(dict(tokens=text, groups=groups, steps=steps, sha256=records.digest(steps)))
    dest = out / 'natural'
    dest.mkdir(exist_ok=False)
    freeze = dict(seeds=SEEDS, plans=plans, exe_sha256=sha256(REPLAY.read_bytes()).hexdigest())
    (out / 'frozen.json').write_text(json.dumps(freeze), encoding='utf8')
    started = perf_counter()
    batches = list(plans.items())
    with ThreadPoolExecutor(2) as pool:
        jobs = [pool.submit(replay, tasks, batches[i::2], dest) for i in range(2)]
        elapsed = sum(job.result() for job in jobs)
    summary = dict(axes=len(review), seeds=len(SEEDS), replays=len(review) * len(SEEDS),
                   worker_seconds=elapsed, seconds=perf_counter() - started)
    (out / 'verify.json').write_text(json.dumps(summary, indent=2), encoding='utf8')
    print(summary)


if __name__ == '__main__':
    parser = argparse.ArgumentParser()
    parser.add_argument('out', type=Path)
    run(parser.parse_args().out)
