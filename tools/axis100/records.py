"""Replayable train-only trajectories. Search evidence and model inputs stay separate."""

import gzip
from hashlib import sha256
import json
import math
import os
from pathlib import Path

import bridge
from pricing import price, validate_condition


def digest(value):
    """The canonical JSON hash used for selected strings by the original search."""
    return sha256(json.dumps(value, sort_keys=True, allow_nan=False).encode()).hexdigest()


def record_key(record):
    return tuple(digest(record[k]) for k in ('config', 'buttons', 'condition', 'target'))


def labels(record):
    q = record['price']
    if q is None or q['has_unknown']:
        return None, None
    return q['low'], q['av'] if q['status'] == 'pass' else None


def _valid_number(x):
    return type(x) in (int, float) and math.isfinite(x) and x >= 0


def _check_step(step, at, focus):
    actions, chosen = step['actions'], step['chosen']
    if type(chosen) is not int or not 0 <= chosen < len(actions) or step['focus'] != focus:
        raise ValueError('invalid selected index or focus history')
    frame = step['frame']
    menus = []
    for row in frame['rows']:
        if not 0 <= row['at'] <= at or (row['status'] in ('menu', 'win') and row['at'] != at):
            raise ValueError('frame does not belong to the selected prefix')
        if row['status'] == 'menu':
            menus.extend(frame['menus'][row['view']])
    if len(set(map(digest, actions))) != len(actions):
        raise ValueError('duplicate action')
    for action in actions:
        if action.keys() == {'button'} and action['button'] in menus:
            continue
        if action.keys() == {'focus'}:
            pin = action['focus']
            if any(pin == {'after': p['after'], 'id': p['id'], 'value': c['value']}
                   for p in frame['points'] for c in p['candidates'] if c['probability'] > 0):
                continue
        if action.keys() != {'stop'} or action['stop'] is not True:
            raise ValueError('not a real menu action')
    visits, pi = step['visits'], step['pi']
    if visits is not None and (len(visits) != len(actions) or not visits[chosen]
                               or any(type(n) is not int or n < 0 for n in visits)):
        raise ValueError('invalid visits')
    if pi is not None and (len(pi) != len(actions) or not all(map(_valid_number, pi))
                           or not math.isclose(math.fsum(pi), 1, abs_tol=1e-6)
                           or (visits is not None and any(p and not n for p, n in zip(pi, visits)))):
        raise ValueError('invalid strategy or target on unvisited action')
    return actions[chosen]


def validate_record(record):
    if record['split'] != 'train' or not record['name'] or not record['source']:
        raise ValueError('only named training trajectories are allowed')
    validate_condition(record['condition'])
    buttons, focus = [], []
    for i, step in enumerate(record['steps']):
        action = _check_step(step, len(buttons), focus)
        if 'button' in action:
            buttons.append(action['button'])
        elif 'focus' in action:
            focus.append(action['focus'])
        elif i + 1 != len(record['steps']):
            raise ValueError('decision after stop')
    if buttons != record['buttons']:
        raise ValueError('price must refer to the selected button string')
    q = record['price']
    if q is not None:
        if (type(q['has_unknown']) is not bool or q['status'] not in ('pass', 'fail', 'unknown')
                or not (_valid_number(q['low']) and _valid_number(q['high']) and q['low'] <= q['high'] <= 1)
                or (not q['has_unknown'] and (q['low'] != q['high'] or q['status'] == 'unknown'))
                or (q['status'] == 'pass' and not _valid_number(q['av']))
                or (q['status'] != 'pass' and q['av'] is not None)):
            raise ValueError('invalid price')
    cold = record.get('cold')
    if cold is None:
        if q is not None:
            raise ValueError('price without unlocked evidence')
        return
    n = len(buttons)
    statuses = {r['status'] for r in cold['rows']}
    for r in cold['rows']:
        if (r['status'] == 'off_focus' or not 0 <= r['at'] <= n
                or (r['status'] in ('win', 'loss', 'menu') and r['at'] != n)
                or (r['status'] in ('early', 'illegal') and r['at'] == n)):
            raise ValueError('cold evidence has a lock or invalid button count')
    unfinished = 'menu' in statuses and statuses.isdisjoint({'win', 'budget', 'unknown'})
    expected = None if unfinished else price(cold, record['target'], record['condition'], explain=False)
    if q != expected:
        raise ValueError('price does not match unlocked evidence')


def write_record(path, record):
    """Publish only a complete file, without replacing any earlier trajectory. Return file SHA256."""
    validate_record(record)
    path = Path(path)
    path.parent.mkdir(parents=True, exist_ok=True)
    payload = json.dumps(record, ensure_ascii=False, separators=(',', ':'), allow_nan=False).encode()
    data = gzip.compress(payload, compresslevel=3, mtime=0)
    temporary = path.with_name(path.name + '.partial')
    stream = temporary.open('xb')
    try:
        with stream:
            stream.write(data)
        os.link(temporary, path)
    finally:
        temporary.unlink()
    return sha256(data).hexdigest()


def read_record(path):
    with gzip.open(path, 'rb') as stream:
        record = json.load(stream)
    validate_record(record)
    return record


def iter_records(directory):
    for path in sorted(Path(directory).rglob('*.json.gz')):
        yield read_record(path)


def samples(record):
    """One per original decision; the trainer masks untried actions in the loss, not the inputs."""
    from encode import encode

    p, av = labels(record)
    prefix = []
    for step in record['steps']:
        actions, visits = step['actions'], step['visits']
        encoded = encode(record['config'], record['target'], prefix, step['frame'], actions, step['focus'],
                         condition=record['condition'], budget=record.get('budget'))
        tried = len(actions) if visits is None else sum(n > 0 for n in visits)
        yield encoded, step['pi'] if tried > 1 else None, p, av
        chosen = actions[step['chosen']]
        if 'button' in chosen:
            prefix = prefix + [chosen['button']]
