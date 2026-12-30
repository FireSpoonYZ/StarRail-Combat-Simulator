"""Fixed-candidate follow-up. Never revise an already-bound key or a generated token."""
import argparse
from collections import Counter
from concurrent.futures import ThreadPoolExecutor
from hashlib import sha256
import json
from pathlib import Path
from time import perf_counter

from corpus import DATA, load
from judge import EXE, Kernel, cold, score

DEEP = 8192
REBIND = 512


def worker(paths, tasks, folder):
    counts = Counter()
    with Kernel(exe=EXE, data=DATA) as kernel:
        for path in paths:
            task = tasks[path.stem]
            result = json.loads(path.read_bytes())
            cache = {}
            old = result['rows']
            pending = {s: r for s, r in old.items() if
                       (r['status'] == 'unbound' and 'budget' in r['pending']) or
                       (r['status'] in ('pass', 'unknown') and 'budget' in r['mass'])}
            if not pending:
                continue
            kernel.load(task.config)
            start = perf_counter()
            for text, original in pending.items():
                v = original
                if original['status'] == 'unbound':
                    v = score(task, kernel, text, cache, bind_cap=REBIND)
                if v['status'] in ('unknown', 'pass') and 'budget' in v['mass']:
                    v = cold(task, kernel, v['buttons'], DEEP)
                if 'buttons' in original:
                    assert v['buttons'] == original['buttons']
                    assert v['low'] + 1e-12 >= original['low'] and v['high'] <= original['high'] + 1e-12
                    assert original['status'] != 'pass' or v['status'] == 'pass'
                counts[original['status'] + ' -> ' + v['status']] += 1
                old[text] = v
            result['seconds_extra'] = perf_counter() - start
            (folder / path.name).write_text(json.dumps(result), encoding='utf8')
            print(task.name, len(pending), round(result['seconds_extra'], 2), flush=True)
    return counts


def run(out):
    info = json.loads((out / 'judge.json').read_bytes())
    assert sha256((out / 'candidates.jsonl').read_bytes()).hexdigest() == info['candidates_sha256']
    assert sha256(EXE.read_bytes()).hexdigest() == info['engine_sha256']
    tasks, _, dev = load()
    tasks.update({t.id: t for t in dev})
    paths = sorted((out / 'scores').glob('*.json'))
    assert set(tasks) == {p.stem for p in paths}
    dest = out / 'recheck'
    dest.mkdir(exist_ok=False)
    before = perf_counter()
    with ThreadPoolExecutor(2) as pool:
        jobs = [pool.submit(worker, paths[i::2], tasks, dest) for i in range(2)]
        counts = sum((job.result() for job in jobs), Counter())
    report = dict(cap=DEEP, bind_cap=REBIND, seconds=perf_counter() - before, counts=counts)
    (out / 'recheck.json').write_text(json.dumps(report, indent=2), encoding='utf8')
    print(report)


if __name__ == '__main__':
    parser = argparse.ArgumentParser()
    parser.add_argument('out', type=Path)
    run(parser.parse_args().out)
