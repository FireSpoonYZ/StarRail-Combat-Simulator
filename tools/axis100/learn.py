"""Train a joint policy on immutable, cold-checked axis100 train trajectories only."""

import argparse
from collections import Counter, defaultdict, deque
from dataclasses import dataclass
from datetime import UTC, datetime
from hashlib import file_digest, sha256
import json
import math
import os
from pathlib import Path
import random
from statistics import fmean, median
import sys
from time import perf_counter

import encode
import numpy as np
import records


# Negative max_hp on public summon views: retain the tasks, never supervise from them.
_QUARANTINE = {f'train-{i:04}' for i in (450, 474, 490, 498, 506, 507)}


def _sha(path):
    with Path(path).open('rb') as f:
        return file_digest(f, 'sha256').hexdigest()


def _utc():
    return datetime.now(UTC).isoformat()


def _emit(stream, data):
    print(json.dumps(data, allow_nan=False, ensure_ascii=False, separators=(',', ':')), file=stream, flush=True)


def _write(path, data):
    with path.open('x', encoding='utf-8') as f:
        _emit(f, data)


def _schema():
    return dict(version=2, schema=encode.SCHEMA, features=encode.FEATURES, encoder=_sha(encode.__file__))


def train_manifest(course=None):
    from roster import load_split
    tasks = load_split('train')
    if course:
        from roster import load_course
        tasks.extend(load_course(course))
    manifest = {}
    for r in tasks:
        if r['split'] != 'train' or r['name'] in manifest:
            raise ValueError('invalid train manifest')
        manifest[r['name']] = records.digest(r['config']), records.digest(r['target'])
    return manifest


def _check_train(row, manifest):
    if manifest.get(row['name']) != (row['key'][0], row['key'][3]):
        raise ValueError('record configuration/target absent from train: ' + row['name'])


def _kind(action):
    if 'button' not in action:
        return 'focus' if 'focus' in action else 'stop'
    command = action['button']['step']['command']
    return command if isinstance(command, str) else command['Cast']['kind']


def _policy(step, pi, av):
    if pi is None:
        return None
    visits = step['visits']
    if visits is None:
        if av is None or len(step.get('tested', ())) != len(pi):
            raise ValueError('distillation needs a completed winner and every sibling probed')
        return pi
    if any(p and not n for p, n in zip(pi, visits, strict=True)):
        raise ValueError('target on an unvisited action')
    return [p if n else None for p, n in zip(pi, visits)] if sum(n > 0 for n in visits) >= 2 else None


def prepare(dirs, out, manifest, policy_sha256=None):
    """Stream lossless ragged float32 matrices once; reuse equal prefixes by file offset."""
    start, utc = perf_counter(), _utc()
    schema = _schema()
    paths = sorted({p for d in dirs for p in d.rglob('*.json.gz')})
    if not paths:
        raise ValueError('no trajectory records')
    out.mkdir(parents=True, exist_ok=False)
    data, index = out / 'features.f32', out / 'index.jsonl'
    counts, offsets, invalid = Counter(), {}, Counter()
    with data.open('xb') as buf, index.open('x', encoding='utf-8') as log:
        def store(x):
            if (x.dtype != np.float32 or x.shape[1:] != (encode.FEATURES,) or not len(x)
                    or not np.isfinite(x).all()):
                raise ValueError('invalid encoding')
            block = x.tobytes()
            digest = sha256(block).digest()
            if digest not in offsets:
                offsets[digest] = buf.tell() // (4 * encode.FEATURES)
                buf.write(block)
            counts['feature_bytes_raw'] += len(block)
            return offsets[digest], len(x)

        for path in paths:
            r = records.read_record(path)
            if r['source'] == 'model_puct':
                if not policy_sha256 or r['model_sha256'] != policy_sha256:
                    raise ValueError('self-play requires an explicit matching policy SHA256')
            elif policy_sha256 or r['source'] == 'uniform_puct':
                raise ValueError('unexpected source; never train on the uniform control')
            p, av = records.labels(r)
            q = r['price']
            bounds = None if q is None else [q['low'], q['high'], q['status'], q['av']]
            row = dict(path=path.as_posix(), sha256=_sha(path), name=r['name'], key=records.record_key(r),
                       source=r['source'], p=p, av=av, bounds=bounds, steps=[])
            _check_train(row, manifest)
            if policy_sha256:
                if int(row['key'][0][:8], 16) % 10 == 0:
                    raise ValueError('self-play must exclude the internal hold bucket')
                row['model_sha256'] = policy_sha256
            counts['records'] += 1
            counts['unresolved' if p is None else 'passed' if av is not None else 'failed'] += 1
            counts['steps'] += len(r['steps'])
            excluded = {i for i, s in enumerate(r['steps']) if len(s['actions']) == 1
                        and 'focus' in s['actions'][0] and s['visits'] is None and s['pi'] is None}
            counts['exploration_focus'] += len(excluded)
            counts['excluded_focus_p'] += len(excluded) if p is not None else 0
            counts['excluded_focus_av'] += len(excluded) if av is not None else 0
            if r['name'] in _QUARANTINE or any(encode.invalid_view(s['frame']) for s in r['steps']):
                invalid[r['name']] += 1
                row['p'] = row['av'] = None
                row['steps'] = [None] * len(r['steps'])
                _emit(log, row)
                continue
            if p is None and not any(s['pi'] is not None for s in r['steps']):
                row['steps'] = [None] * len(r['steps'])
                _emit(log, row)
                continue
            for step, (x, pi, prob, clock) in zip(r['steps'], records.samples(r), strict=True):
                if (prob, clock) != (p, av) or len(x.actions) != len(step['actions']):
                    raise ValueError('record labels or action order not aligned')
                pi = _policy(step, pi, av)
                if (pi is None and p is None) or len(row['steps']) in excluded:
                    row['steps'].append(None)
                    continue
                counts['usable'] += 1
                counts['policy'] += pi is not None
                counts['p'] += p is not None
                counts['av'] += av is not None
                action = step['actions'][step['chosen']]
                row['steps'].append(dict(tokens=store(x.tokens), actions=store(x.actions), pi=pi,
                                         tree=step['visits'] is not None, kind=_kind(action)))
            _emit(log, row)
    if schema != _schema():
        raise RuntimeError('encoder changed during preparation')
    result = dict(utc=utc, end=_utc(), argv=sys.argv, seconds=perf_counter() - start, counts=counts, quarantine=invalid,
                  schema=schema, manifest_sha256=records.digest(manifest), learn_sha256=_sha(__file__),
                  policy_sha256=policy_sha256,
                  records_sha256=_sha(records.__file__), feature_bytes=data.stat().st_size,
                  sha256={p.name: _sha(p) for p in (data, index)})
    _write(out / 'shard.json', result)
    return result


@dataclass(slots=True)
class Sample:
    ref: tuple[int, int, int]
    x: encode.Encoded
    pi: list | None
    p: float | None
    av: float | None
    kind: str
    tree: bool
    config: str

    def labels(self):
        return self.x, self.pi, self.p, self.av

    def width(self):
        return max(len(self.x.tokens), len(self.x.actions))


def _intersect(a, b):
    """The same cold string must satisfy every earlier exact bound, including its clock."""
    if a is None or b is None:
        return b if a is None else a
    lo, hi = max(a[0], b[0]), min(a[1], b[1])
    statuses = {a[2], b[2]} - {'unknown'}
    if lo > hi or len(statuses) > 1:
        raise ValueError('conflicting cold bounds for one fixed string')
    return lo, hi, next(iter(statuses), 'unknown'), min((x[3] for x in (a, b) if x[3] is not None), default=None)


def load_shards(dirs, manifest, base=None, *, policy_sha256=None, overlaps=None):
    """An identical cold axis is one trajectory, not one vote per replay or seed."""
    chosen, buffers, hashes, bounds = {}, [], [], {}
    accepted = {records.digest(manifest), records.digest(base or manifest)}
    counts = Counter()
    for shard, path in enumerate(dirs):
        meta = json.loads((path / 'shard.json').read_text(encoding='utf-8'))
        hashes.append(_sha(path / 'shard.json'))
        if meta['schema'] != _schema() or meta['manifest_sha256'] not in accepted:
            raise ValueError('stale features or different train manifest')
        if meta.get('policy_sha256') and meta['policy_sha256'] != policy_sha256:
            raise ValueError('different self-play policy')
        for name in ('features.f32', 'index.jsonl'):
            if _sha(path / name) != meta['sha256'][name]:
                raise ValueError('damaged training shard: ' + name)
        data = path / 'features.f32'
        buffers.append(np.memmap(data, dtype=np.float32, mode='r').reshape(-1, encode.FEATURES)
                       if data.stat().st_size else None)
        with (path / 'index.jsonl').open(encoding='utf-8') as stream:
            for index, line in enumerate(stream):
                r = json.loads(line)
                _check_train(r, manifest)
                if (r['source'] == 'uniform_puct' or (r['source'] == 'model_puct'
                        and (not policy_sha256 or policy_sha256 != r.get('model_sha256')))):
                    raise ValueError('unapproved policy in shard')
                if r['name'] in _QUARANTINE and (r['p'] is not None or any(r['steps'])):
                    raise ValueError('quarantined configuration used for training')
                key = tuple(r['key'])
                counts['records'] += 1
                bounds[key] = _intersect(bounds.get(key), r['bounds'])
                choices = [s for s in r['steps'] if s and s['pi'] is not None]
                rank = (r['p'] is not None, sum(s['tree'] for s in choices), len(choices))
                if key in chosen:
                    old = chosen[key][-1]
                    if (r['p'] is not None and old['p'] is not None
                            and (r['p'], r['av']) != (old['p'], old['av'])):
                        raise ValueError('conflicting resolved labels for one fixed string')
                    if r['source'] == 'model_puct' and old['source'] != 'model_puct':
                        keep = any(old['steps'])
                        counts['selfplay_overlaps_excluded' if keep else 'selfplay_replaces_empty'] += 1
                        if overlaps is not None:
                            overlaps.append(dict(key=key, previous=old['path'], incoming=r['path'],
                                                 excluded=keep, incoming_policy_steps=len(choices)))
                        if keep:
                            continue  # Preserve exactly the same reference half in the control arm.
                    elif old['source'] == 'model_puct' and r['source'] != 'model_puct':
                        raise ValueError('append self-play after the common shards')
                    if rank <= chosen[key][0]:
                        continue
                chosen[key] = (rank, shard, index, r)

    train, hold = [], []
    counts['distinct_axes'] = len({k[:2] for k in chosen})
    counts['distinct_tasks_axes'] = len(chosen)
    for key, (_, shard, index, r) in chosen.items():
        if r['av'] is not None and r['av'] > bounds[key][3]:
            raise ValueError('conflicting cold clock for one fixed string')
        dest = hold if int(key[0][:8], 16) % 10 == 0 else train
        prefix = 'hold_' if dest is hold else 'train_'
        counts[prefix + 'records'] += 1
        counts[prefix + ('unresolved' if r['p'] is None else 'passed' if r['av'] is not None else 'failed')] += 1
        for j, info in enumerate(r['steps']):
            if info is None:
                continue
            x = encode.Encoded(*(buffers[shard][offset:offset+n] for offset, n in (info['tokens'], info['actions'])))
            dest.append(Sample((shard, index, j), x, info['pi'], r['p'], r['av'], info['kind'], info['tree'], key[0]))
    for tag, rows in (('train', train), ('hold', hold)):
        counts[tag + '_configs'] = len({s.config for s in rows})
        counts[tag + '_steps'] = len(rows)
        for name, count in coverage(rows).items():
            counts[tag + '_' + name] = count
        for name, count in signals(rows).items():
            counts[tag + '_' + name] = count
    return train, hold, counts, hashes


def coverage(rows):
    choices, menus, configs, probs = {}, set(), set(), defaultdict(set)
    for s in rows:
        state = sha256(s.x.tokens).digest()
        if s.p is not None:
            probs[state].add(s.p)
        if s.pi is not None:
            configs.add(s.config)
            menu = state, sha256(s.x.actions).digest()
            menus.add(menu)
            tested = tuple(i for i, p in enumerate(s.pi) if p is not None)
            peak = max(s.pi[i] for i in tested)
            top = {i for i in tested if s.pi[i] == peak}
            choices.setdefault((menu, tested), top).intersection_update(top)
    return dict(policy_configs=len(configs), policy_menus=len(menus), tested_menus=len(choices),
                conflict_menus=sum(not common for common in choices.values()),
                p_states=len(probs), p_conflicts=sum(len(outcomes) > 1 for outcomes in probs.values()))


def signals(rows):
    result = Counter(pi=0, p=0, av=0)
    for s in rows:
        result['p'] += s.p is not None
        result['av'] += s.av is not None
        if s.p is not None:
            result['p_zero' if s.p == 0 else 'p_one' if s.p == 1 else 'p_partial'] += 1
        if s.pi is not None:
            result['pi'] += 1
            result['tree_pi' if s.tree else 'distill_pi'] += 1
            if s.p is None:
                result['pi_without_value'] += 1
            result['pi_' + s.kind] += 1
            result['tested_actions'] += sum(p is not None for p in s.pi)
            result['offered_actions'] += len(s.pi)
    return result


class Replay:
    """Mix by task, not by number of rollouts. Never repeat a decision in one batch."""

    def __init__(self, rows, seed):
        if not rows:
            raise ValueError('no usable training examples outside hold bucket')
        self.rows, self.rng = rows, random.Random(seed)
        groups = defaultdict(lambda: defaultdict(list))
        for i, s in enumerate(rows):
            groups['all'][s.config].append(i)
            if s.pi is not None:
                if s.av is not None:
                    groups['win'][s.config].append(i)
                if s.tree:
                    groups['search'][s.config].append(i)
                groups['choice'][s.kind].append(i)
            elif s.p is not None and s.av is None:
                groups['fail'][s.config].append(i)
        pools = {k: list(g.values()) for k, g in groups.items()}
        self.pools = [pools[k] for k in ('win', 'search', 'choice', 'all', 'fail', 'all') if k in pools]

    def draw(self, batch, tokens):
        selected, seen, width = [], set(), 0
        order = self.rng.sample(self.pools, len(self.pools))
        for j in range(min(batch, len(self.rows))):
            pool = order[j % len(order)]
            for _ in range(8):
                i = self.rng.choice(self.rng.choice(pool))
                if i not in seen:
                    break
            else:
                i = self.rng.randrange(len(self.rows))
                while i in seen:
                    i = (i + 1) % len(self.rows)
            s = self.rows[i]
            width = max(width, s.width())
            if width * (j + 1) > tokens:
                if not selected:
                    raise ValueError('single sample exceeds --tokens; no token truncation allowed')
                break
            selected.append(s)
            seen.add(i)
        return selected


class MenuPool:
    """Shuffle each menu once per cycle; alternate its sibling histories on later cycles."""

    def __init__(self, rows, seed):
        self.rng = random.Random(seed)
        self.menus = defaultdict(deque)
        self.pending = deque()
        for s in rows:
            key = s.config, sha256(s.x.tokens).digest(), sha256(s.x.actions).digest()
            self.menus[key].append(s)
        if not self.menus:
            raise ValueError('empty paired replay pool')
        for queue in self.menus.values():
            self.rng.shuffle(queue)

    def take(self, seen):
        # If a quota collision blocks the tail of a cycle, borrow from the next one.
        for _ in range(2):
            for _ in range(len(self.pending)):
                key = self.pending.popleft()
                if key not in seen:
                    seen.add(key)
                    queue = self.menus[key]
                    item = queue[0]
                    queue.rotate(-1)
                    return item
                self.pending.append(key)
            self.pending.extend(self.rng.sample(list(self.menus), len(self.menus)))
        raise ValueError('not enough distinct menus for paired replay')


class PairedReplay:
    """Keep the winner and all-signal halves identical across old-policy vs self-play runs."""

    def __init__(self, rows, seed, mix):
        old = [s for s in rows if not s.tree]
        self.all = MenuPool(old, seed)
        self.win = MenuPool([s for s in old if s.pi is not None and s.av is not None], seed + 1)
        self.front = MenuPool([s for s in rows if s.pi is not None and s.tree == (mix == 'selfplay')], seed + 2)

    def draw(self, batch, tokens):
        seen = set()
        win = [self.win.take(seen) for _ in range(batch // 4)]
        mixed = [self.all.take(seen) for _ in range(batch // 4)]
        rows = [self.front.take(seen) for _ in range(batch // 2)] + win + mixed
        if len(rows) != batch or batch * max(s.width() for s in rows) > tokens:
            raise ValueError('paired batch cannot truncate examples or change quotas')
        return rows


def rate(step, steps, peak):
    warm = min(steps, max(6, math.ceil(steps * .05)))
    if step <= warm:
        return peak * step / warm
    return peak * (.6 + .4 * math.cos(math.pi * (step - warm) / (steps - warm)))


def constants(train):
    roots = [s for s in train if s.ref[2] == 0]
    ps = [s.p for s in roots if s.p is not None]
    avs = [s.av for s in roots if s.av is not None]
    return dict(mean_p=fmean(ps) if ps else None, median_av=median(avs) if avs else None,
                n_p=len(ps), n_av=len(avs))


def diagnose(policy, rows, batch, baseline):
    """Off-policy train-holdout measurements, not independent search or promotion."""
    n, sums = Counter(root_p=0, root_av=0, policy=0), Counter()
    p_configs, av_configs = set(), set()
    for i in range(0, len(rows), batch):
        part = rows[i:i + batch]
        predictions = policy.predict_batch([s.x for s in part])
        for s, (probs, p, av) in zip(part, predictions, strict=True):
            if s.ref[2] == 0 and s.p is not None:
                n['root_p'] += 1
                p_configs.add(s.config)
                sums['root_p'] += (p - s.p) ** 2
                if baseline['n_p']:
                    sums['p_const'] += (baseline['mean_p'] - s.p) ** 2
                if s.av is not None:
                    n['root_av'] += 1
                    av_configs.add(s.config)
                    sums['root_av'] += abs(av - s.av)
                    if baseline['n_av']:
                        sums['av_const'] += abs(baseline['median_av'] - s.av)
            if s.pi is not None:
                pairs = [(a, b) for a, b in zip(probs, s.pi, strict=True) if b is not None]
                z = max(1e-30, math.fsum(a for a, _ in pairs))
                n['policy'] += 1
                sums['policy'] -= math.fsum(b * math.log(max(a / z, 1e-30)) for a, b in pairs)
                sums['hit'] += max(pairs, key=lambda pair: pair[0])[1] == max(b for _, b in pairs)
                sums['uniform'] += math.log(len(pairs))
    n.update(p_configs=len(p_configs), av_configs=len(av_configs))
    return dict(n=dict(n), root_p_mse=sums['root_p'] / n['root_p'] if n['root_p'] else None,
                root_av_mae=sums['root_av'] / n['root_av'] if n['root_av'] else None,
                p_const_mse=sums['p_const'] / n['root_p'] if n['root_p'] and baseline['n_p'] else None,
                av_const_mae=sums['av_const'] / n['root_av'] if n['root_av'] and baseline['n_av'] else None,
                uniform_ce=sums['uniform'] / n['policy'] if n['policy'] else None,
                pi_ce=sums['policy'] / n['policy'] if n['policy'] else None,
                pi_top1=sums['hit'] / n['policy'] if n['policy'] else None)


def _resume(path, run):
    info = json.loads((path.parent / 'checkpoint.json').read_text(encoding='utf-8'))
    # One-way E1 -> E1a repair. The 659 L1 training/diagnostic matrices match byte for byte.
    migrated = (info['sha256'] == '93a125bae8d90560149edf7825eb42821b9bcbde1248bfdd3dd7dfc529846589'
                and info['schema'] == dict(version=2, schema=1, features=160,
                                           encoder='53d238a4082922a39f5d05a08bf7f5cfc2de4a8cb0d0c4352deb4e7631cfe2b4')
                and run['schema'] == dict(info['schema'],
                                          encoder='f87fa542e9757d3da3f3c77954f0d869d82b427726cc5ffd1d638f9bf65473a5'))
    if (_sha(path) != info['sha256'] or info['size'] != run['size']
            or (info['schema'] != run['schema'] and not migrated)
            or info['manifest_sha256'] != run['manifest_sha256']):
        raise ValueError('incompatible resume file or training lineage')
    return info


def _checkpoint(policy, out, run):
    path = out / 'resume.pt'
    policy.save(path, optimizer=True)
    info = dict(sha256=_sha(path), steps=policy.steps, size=policy.size, schema=run['schema'],
                manifest_sha256=run['manifest_sha256'])
    temp = out / 'checkpoint.tmp'
    _write(temp, info)
    temp.replace(out / 'checkpoint.json')
    return info


def optimize(args, policy, train, hold, log, run, cuda=None):
    # Fail before any step, rather than dropping long or action-rich examples.
    width = max(s.width() for s in train + hold)
    if width > args.tokens:
        raise ValueError(f'largest example ({width}) exceeds --tokens; no truncation allowed')
    batch = min(args.batch, args.tokens // width)
    if args.mix != 'legacy' and batch != args.batch:
        raise ValueError('paired replay requires enough tokens for the largest padded batch')
    replay = Replay(train, args.seed) if args.mix == 'legacy' else PairedReplay(train, args.seed, args.mix)
    fit = random.Random(args.seed).sample(train, min(len(train), 512))
    baseline = constants(train)
    calibration = dict(before=diagnose(policy, hold, batch, baseline))
    training = dict(before=diagnose(policy, fit, batch, baseline))
    _emit(log, dict(kind='hold', step=policy.steps, **calibration['before']))
    _emit(log, dict(kind='fit', step=policy.steps, **training['before']))
    total, weighted, unique = Counter(), Counter(), set()
    grad_max = elapsed = gpu_seconds = 0.
    start_step = policy.steps
    if cuda:
        cuda.empty_cache()
        begin, end = cuda.Event(enable_timing=True), cuda.Event(enable_timing=True)
    for i in range(1, args.steps + 1):
        rows = replay.draw(args.batch, args.tokens)
        n = signals(rows)
        lr = rate(i, args.steps, args.lr)
        tick = perf_counter()
        if cuda:
            begin.record()
        loss = policy.update([s.labels() for s in rows], lr=lr, p_weight=args.p_weight, av_weight=args.av_weight)
        if cuda:
            end.record()
            end.synchronize()
            gpu_seconds += begin.elapsed_time(end) / 1000
        elapsed += perf_counter() - tick
        if policy.steps != start_step + i or not all(map(math.isfinite, loss.values())):
            raise RuntimeError('invalid update or skipped gradient')
        total.update(n)
        total['draws'] += len(rows)
        total['clipped_updates'] += loss['grad_norm'] > 1
        unique.update(s.ref for s in rows)
        grad_max = max(grad_max, loss['grad_norm'])
        for key, den in (('policy', 'pi'), ('p', 'p'), ('av', 'av')):
            weighted[key] += loss[key] * n[den]
        event = dict(kind='update', step=policy.steps, refs=[s.ref for s in rows], n=n,
                     max_tokens=max(len(s.x.tokens) for s in rows), max_actions=max(len(s.x.actions) for s in rows),
                     lr=lr, loss=loss, update_seconds=elapsed, cuda_seconds=gpu_seconds)
        if i == 1:
            event['targets'] = [dict(pi=s.pi, p=s.p, av=s.av) for s in rows]
            if cuda:
                import torch
                grads = {k: p.grad for k, p in policy.model.named_parameters() if p.grad is not None}
                event['grad_max_abs'] = dict(zip(grads, torch.stack([g.abs().amax() for g in grads.values()]).tolist()))
                event['grad_numel'] = sum(g.numel() for g in grads.values())
                del grads
        _emit(log, event)
        if cuda and (i % args.save_every == 0 or i == args.steps):
            policy.optimizer.zero_grad(set_to_none=True)
            cuda.empty_cache()
        if i % args.save_every == 0 and i < args.steps:
            recovery = args.out / f'recovery-{policy.steps}'
            recovery.mkdir()
            _emit(log, dict(kind='checkpoint', path=str(recovery), **_checkpoint(policy, recovery, run)))
    calibration['after'] = diagnose(policy, hold, batch, baseline)
    training['after'] = diagnose(policy, fit, batch, baseline)
    if cuda:
        cuda.empty_cache()
    _emit(log, dict(kind='hold', step=policy.steps, **calibration['after']))
    _emit(log, dict(kind='fit', step=policy.steps, **training['after']))
    loss = {key: weighted[key] / total[den] if total[den] else None
            for key, den in (('policy', 'pi'), ('p', 'p'), ('av', 'av'))}
    return dict(start_step=start_step, steps=policy.steps, updates=args.steps, draws=total,
                unique_steps=len(unique), unique_records=len({ref[:2] for ref in unique}),
                seconds_updating=elapsed, updates_per_second=args.steps / elapsed,
                cuda_seconds=gpu_seconds, grad_max=grad_max, loss=loss, constants=baseline, hold=calibration, fit=training)


def arguments(argv=None):
    parser = argparse.ArgumentParser(description=__doc__)
    inputs = parser.add_mutually_exclusive_group(required=True)
    inputs.add_argument('--records', nargs='+', type=Path, help='train-only input directories')
    inputs.add_argument('--shards', nargs='+', type=Path, help='previous --prepare-only outputs')
    parser.add_argument('--out', type=Path, required=True, help='new directory, never overwritten')
    parser.add_argument('--prepare-only', action='store_true', help='pre-encode without torch or a simulator')
    parser.add_argument('--resume', type=Path, help='resume.pt from an earlier generation; retain AdamW state')
    parser.add_argument('--course', choices=['c1'], help='also admit the signed train-only curriculum')
    parser.add_argument('--policy-sha256', help='only admit self-play from this frozen policy')
    parser.add_argument('--mix', choices=['legacy', 'control', 'selfplay'], default='legacy')
    parser.add_argument('--size', choices=('large', 'small'), default='large')
    parser.add_argument('--device', choices=('cpu', 'cuda'), default='cpu')
    parser.add_argument('--seed', type=int, default=480)
    parser.add_argument('--steps', type=int, default=100)
    parser.add_argument('--batch', type=int, default=16)
    parser.add_argument('--tokens', type=int, default=768, help='cap padded state and action rows per update')
    parser.add_argument('--lr', type=float, help='peak, after a 5%% (at least 6 steps) warmup then cosine decay')
    parser.add_argument('--p-weight', type=float, default=.25)
    parser.add_argument('--av-weight', type=float, default=.25)
    parser.add_argument('--save-every', type=int, default=500, help='steps between recovery snapshots')
    args = parser.parse_args(argv)
    if args.lr is None:
        args.lr = 4e-5 if args.size == 'large' else 8e-4
    if (args.seed < 0 or min(args.steps, args.batch, args.tokens, args.save_every) < 1
            or not all(0 < x < math.inf for x in (args.lr, args.p_weight, args.av_weight))):
        parser.error('positive budgets, learning rate and head weights required')
    if args.policy_sha256 and (len(args.policy_sha256) != 64 or any(x not in '0123456789abcdef' for x in args.policy_sha256)):
        parser.error('expected lower-case --policy-sha256')
    if not args.prepare_only and args.mix in ('control', 'selfplay'):
        if args.batch % 4 or bool(args.policy_sha256) != (args.mix == 'selfplay'):
            parser.error('paired runs require a multiple of 4 and the model hash only for selfplay')
    if args.prepare_only and (not args.records or args.resume):
        parser.error('--prepare-only needs --records and no checkpoint')
    if args.out.exists():
        parser.error('output already exists: ' + str(args.out))
    return args


def main(argv=None):
    args = arguments(argv)
    start, utc = perf_counter(), _utc()
    manifest = train_manifest(args.course)
    if args.prepare_only:
        print(json.dumps(prepare(args.records, args.out, manifest, args.policy_sha256), ensure_ascii=False))
        return
    args.out.mkdir(parents=True, exist_ok=False)
    if args.records:
        args.shards = [args.out / 'shard']
        prepare(args.records, args.shards[0], manifest, args.policy_sha256)
    base = train_manifest() if args.course else manifest
    overlaps = []
    train, hold, counts, hashes = load_shards(args.shards, manifest, base, policy_sha256=args.policy_sha256,
                                             overlaps=overlaps)
    if args.policy_sha256:
        _write(args.out / 'overlaps.json', overlaps)
    if not train:
        raise ValueError('no usable gradient rows in this train slice')
    run = dict(utc=utc, argv=sys.argv, shard_sha256=hashes, shards=list(map(str, args.shards)),
               schema=_schema(), manifest_sha256=records.digest(manifest), size=args.size, seed=args.seed,
               counts=counts, device=args.device, lr=args.lr, p_weight=args.p_weight, av_weight=args.av_weight,
               mix=args.mix, policy_sha256=args.policy_sha256,
               learn_sha256=_sha(__file__), net_sha256=_sha(Path(__file__).with_name('net.py')))
    if args.resume:
        run['parent'] = _resume(args.resume, run)
    _write(args.out / 'run.json', run)
    import torch
    from net import Policy
    torch.set_num_threads(1)
    cuda = torch.cuda if args.device == 'cuda' else None
    if cuda:
        cuda.set_per_process_memory_fraction(min(1., 3500 * 2**20 / cuda.get_device_properties(0).total_memory))
    if args.resume:
        policy = Policy.load(args.resume, args.device, resume=True)
        if policy.steps != run['parent']['steps'] or policy.size != args.size:
            raise ValueError('checkpoint step or size mismatch')
    else:
        policy = Policy(size=args.size, device=args.device, seed=args.seed)
        policy.save(args.out / 'initial.pt')
        run['initial_sha256'] = _sha(args.out / 'initial.pt')
    with (args.out / 'events.jsonl').open('x', encoding='utf-8') as log:
        result = optimize(args, policy, train, hold, log, run, cuda)
        policy.save(args.out / 'last.pt')
        checkpoint = _checkpoint(policy, args.out, run)
    if cuda:
        result.update(gpu=cuda.get_device_name(0), peak_allocated=cuda.max_memory_allocated(),
                      peak_reserved=cuda.max_memory_reserved())
    result.update(run, parameters=policy.n_params, amp=policy.amp, torch=torch.__version__,
                  last_sha256=_sha(args.out / 'last.pt'), resume_sha256=checkpoint['sha256'],
                  events_sha256=_sha(args.out / 'events.jsonl'), end=_utc(), seconds=perf_counter() - start)
    _write(args.out / 'summary.json', result)
    print(json.dumps(result, ensure_ascii=False, allow_nan=False))


if __name__ == '__main__':
    for variable in ('OMP_NUM_THREADS', 'MKL_NUM_THREADS', 'OPENBLAS_NUM_THREADS'):
        os.environ[variable] = '1'
    main()
