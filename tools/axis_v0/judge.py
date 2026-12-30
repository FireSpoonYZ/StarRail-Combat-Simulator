"""Bind already-generated token sequences once, then cold-price the frozen buttons."""
import argparse
from collections import Counter, defaultdict
from concurrent.futures import ThreadPoolExecutor
from hashlib import sha256
import json
from pathlib import Path
from time import perf_counter

from corpus import DATA, ROOT, VOCAB, load, parse, records
from engine import Kernel
from pricing import price

BUILD = ROOT / 'target/axis-transformer-v0/build/release/examples'
EXE = BUILD / 'axis_search.exe'
BIND_CAP = 64
PRICE_CAP = 128
RETRY_CAP = 512


def rejection(command, available):
    if any(option[0] == command[0] for option in available):
        return 'target'
    if command == ('WAIT',):
        return 'wait'
    if command == ('CONFIRM',):
        return 'confirm'
    if '.U' in command[0]:
        return 'ult'
    return 'actor_or_skill'


def menu(task, kernel, buttons, cap=BIND_CAP):
    # From scratch: the split cap must not depend on earlier queries or baseline order.
    frame = kernel.probe(buttons, cap=cap, detail=False, cold=True)
    unpriced, ended, options, weights = 0., 0., {}, Counter()
    reasons = Counter()
    for row in frame['rows']:
        if row['status'] in ('unknown', 'budget', 'off_focus'):
            unpriced += row['w']
            reasons[row['status']] += row['w']
        elif row['status'] in ('win', 'loss'):
            ended += row['w']
        elif row['status'] == 'menu':
            weights[row['view']] += row['w']
    for view, mass in weights.items():
        seen = set()
        for b in frame['menus'][view]:
            intent = task.action(b)
            if not intent:
                continue
            if intent in seen:
                raise ValueError('ambiguous command within one menu')
            seen.add(intent)
            key = records.digest(b)
            choices = options.setdefault(intent, {})
            if key not in choices:
                choices[key] = [0., b]
            choices[key][0] += mass
    # Never combine probabilities of different strict anchors / automatic target lists.
    chosen = {intent: max(by_key.values(), key=lambda v: v[0])[1]
              for intent, by_key in options.items()}
    return chosen, unpriced, ended, dict(reasons)


def score(task, kernel, text, cache, *, bind_cap=BIND_CAP):
    try:
        commands = parse(text.split())
    except ValueError as e:
        return dict(status='invalid', reason=str(e), at=0)
    if not commands:
        return dict(status='invalid', reason='empty', at=0)
    buttons = []
    for i, command in enumerate(commands):
        prefix = tuple(commands[:i])
        if prefix not in cache:
            cache[prefix] = menu(task, kernel, buttons, bind_cap)
        available, unresolved, ended, why = cache[prefix]
        if command not in available:
            reason = rejection(command, available) if available else 'early' if ended else 'no_menu'
            return dict(status='unbound' if unresolved else 'invalid', reason=reason,
                        at=i, wanted=command, available=list(available), pending=why)
        buttons.append(available[command])
    # No model calls, token edits, waiting, target changes or branch-specific substitutions.
    result = cold(task, kernel, buttons, PRICE_CAP)
    if result['status'] == 'unknown' and 'budget' in result['mass']:
        result = cold(task, kernel, buttons, RETRY_CAP)
    return result


def cold(task, kernel, buttons, cap):
    f = kernel.probe(buttons, cap=cap, detail=False, cold=True)
    bill = price(f, task.target, explain=False)
    masses = Counter()
    for row in f['rows']:
        masses[row['status']] += row['w']
    reason = max(masses, key=masses.get)
    return dict(status=bill['status'], reason=reason, at=len(buttons), buttons=buttons,
                low=bill['low'], high=bill['high'], av=bill['av'], cap=cap, mass=dict(masses),
                splits=f['stats']['chances'])


def worker(group, tasks, folder):
    count = 0
    with Kernel(exe=EXE, data=DATA) as kernel:
        for task_id, texts in group:
            task = tasks[task_id]
            kernel.load(task.config)
            cache = {}
            started = perf_counter()
            rows = {text: score(task, kernel, text, cache) for text in sorted(texts)}
            elapsed = perf_counter() - started
            result = dict(id=task_id, name=task.name, seconds=elapsed, prefixes=len(cache), rows=rows)
            (folder / (task_id + '.json')).write_text(json.dumps(result), encoding='utf8')
            count += len(rows)
            print(task.name, len(rows), len(cache), round(elapsed, 2),
                  dict(Counter(r['status'] for r in rows.values())), flush=True)
    return count


def run(out):
    tasks, _, dev = load()
    tasks.update({t.id: t for t in dev})
    raw = (out / 'candidates.jsonl').read_bytes()
    run = json.loads((out / 'run.json').read_bytes())
    assert run['vocab'] == VOCAB
    groups = defaultdict(set)
    for line in raw.splitlines():
        row = json.loads(line)
        assert tasks[row['id']].name == row['name']
        assert row['id'] in run['folds'][row['fold']]['test']
        assert len(row['candidates']) == run['samples']
        groups[row['id']].update(row['candidates'])
    assert set(groups) == set(tasks)
    folder = out / 'scores'
    folder.mkdir(exist_ok=False)
    info = dict(candidates_sha256=sha256(raw).hexdigest(), engine_sha256=sha256(EXE.read_bytes()).hexdigest(),
                bind_cap=BIND_CAP, price_cap=PRICE_CAP, retry_cap=RETRY_CAP, workers=2)
    started = perf_counter()
    ids = list(groups.items())
    with ThreadPoolExecutor(info['workers']) as pool:
        futures = [pool.submit(worker, ids[i::info['workers']], tasks, folder)
                   for i in range(info['workers'])]
        info['unique'] = sum(f.result() for f in futures)
    info['seconds'] = perf_counter() - started
    (out / 'judge.json').write_text(json.dumps(info, indent=2), encoding='utf8')
    print(info)


if __name__ == '__main__':
    parser = argparse.ArgumentParser()
    parser.add_argument('out', type=Path)
    run(parser.parse_args().out)
