"""Episode search: first certify one unchanged greedy run, then branch with a batched network."""

from collections import Counter
from dataclasses import dataclass
import math
import random
from time import perf_counter

import bridge
from pins import proposals
from pricing import price
from records import digest
from search import _buttons, _key, _normalize, _rank, _UNRESOLVED
import tree


@dataclass(slots=True)
class _Prefix:
    buttons: list
    focus: list
    frame: dict
    actions: list
    parent: int
    score: float
    skip: int | None = None


def _predict(policy, config, target, parents, condition, budget, batch_size, stats):
    if policy is None:
        for n in parents:
            yield [1 / len(n.actions)] * len(n.actions), .5
        return
    for i in range(0, len(parents), batch_size):
        group = parents[i:i + batch_size]
        before = perf_counter()
        inputs = [policy.encode(config, target, n.buttons, n.frame, n.actions, n.focus,
                                condition=condition, budget=budget) for n in group]
        stats['encode_seconds'] += perf_counter() - before
        before = perf_counter()
        outputs = policy.predict_batch(inputs)
        stats['inference_seconds'] += perf_counter() - before
        stats['model_calls'] += 1
        stats['model_samples'] += len(group)
        stats['max_batch'] = max(stats['max_batch'], len(group))
        for n, (weights, p, av) in zip(group, outputs, strict=True):
            if len(weights) != len(n.actions) or not (0 <= p <= 1 and 0 <= av < math.inf):
                raise ValueError('invalid policy prediction')
            value = p * (1 + (target['av'] + 1) / (target['av'] + 1 + av)) / 2
            yield _normalize(weights), value


def _state(buttons, focus):
    return digest(buttons), tuple(sorted(map(_key, focus)))


def _command(button):
    return _key((button['step']['command'], button['binding']))


def _groups(edge):
    _, _, _, buttons, _, parent, action, _, _ = edge
    opening = _command(buttons[0]) if buttons else None
    if 'button' in action:
        b = action['button']
        cmd = b['step']['command']
        family = cmd if isinstance(cmd, str) else cmd['Cast']['kind']
        command = _command(b)
    else:
        family = 'focus'
        command = _key(action['focus'])
    return tuple(enumerate((opening, parent, family, command)))


def _diverse(edges, limit, seen):
    """First edge by model, then discount repeated public groups without banning a move."""
    pool = {}
    for edge in sorted(edges, key=lambda e: e[:2], reverse=True):
        key = edge[2]
        if key not in seen and key not in pool:
            pool[key] = edge, _groups(edge)
    chosen, strings, counts = [], set(), Counter()

    def score(key):
        edge, groups = pool[key]
        duplicates = sum(counts[g] for g in groups)
        return key[0] not in strings, edge[0] - math.log(4) * duplicates, edge[1]

    while pool and len(chosen) < limit:
        key = max(pool, key=score)
        edge, groups = pool.pop(key)
        counts.update(groups)
        strings.add(key[0])
        chosen.append(edge)
    return chosen


def _order_pending(pending):
    """Reserve a trial for the best upper bound; an unexpanded history is not a loss."""
    ranked = sorted(pending.items(), key=lambda item: item[1][0], reverse=True)
    if not ranked:
        return
    # Use one slot for a possible upset even if other candidates have more visible wins.
    hopeful = max(ranked, key=lambda item: (item[1][0][1], item[1][0][2], -item[1][0][0]))
    yield hopeful
    for item in ranked:
        if item != hopeful and item[1][0][0] > 0:
            yield item


def solve(kernel, config, target, policy, *, condition=None, simulations=4, depth=32,
          cap=12, top=3, verify_cap=128, seed=480, train=False, focus_limit=2, batch_size=8):
    """Evaluation only. Simulations is the per-layer width, not PUCT visits or extra cold probes."""
    if train:
        raise ValueError('guided evaluation does not generate visit labels')
    if type(simulations) is not int or simulations < 0:
        raise ValueError('invalid simulations')
    started = perf_counter()
    # With zero tree simulations train=True only retains the frames; no noise or extra moves.
    result = tree.solve(kernel, config, target, policy, condition=condition, simulations=0,
                        depth=depth, cap=cap, top=top, verify_cap=verify_cap, seed=seed,
                        train=bool(simulations), focus_limit=focus_limit, batch_size=batch_size)
    if not simulations:
        return result
    steps, budget = result.pop('steps'), result.pop('budget')
    result.pop('buttons')
    result.pop('price')
    result.pop('cold')
    budget = dict(budget, simulations=simulations)
    stats, axes = result['stats'], result['axes']
    stats.update(method='guided', train=False, simulations=simulations, branches=[],
                 bare_probes=stats['probes'], bare_seconds=stats['seconds'], bare_verified=stats['verified'],
                 extra_verify_limit=2 * top, skipped_stops=0, guided_focus=0, guided_probes=0,
                 pending_checks=[])
    for axis in axes:
        axis['prediction'] = None  # The only prediction is for the independent greedy path.
    checked = {stats['selected_buttons_sha256']} if stats['verified'] else set()
    pending = {}
    rng = random.Random(seed)

    def full():
        return (stats['verified'] - stats['bare_verified'] >= 2 * top
                or sum(a['price']['status'] == 'pass' for a in axes) >= top)

    def probe(buttons, focus, limit, cold=False):
        before = perf_counter()
        f = kernel.probe(buttons, focus=focus, cap=limit, detail=True, cold=cold)
        stats['probe_seconds'] += perf_counter() - before
        counts = f.get('stats', {})
        stats['probes'] += 1
        stats['guided_probes'] += 1
        stats['verified'] += int(cold)
        for k in ('chances', 'submitted', 'resumed', 'replayed'):
            stats[k] += counts.get(k, 0)
        stats['kernel_seconds'] += counts.get('seconds', 0.)
        return f

    def verify(key, buttons):
        if key in checked or full():
            return
        f = probe(buttons, [], verify_cap, cold=True)
        checked.add(key)
        statuses = {r['status'] for r in f['rows']}
        if 'off_focus' in statuses:
            raise ValueError('unlocked replay returned off_focus')
        if 'menu' in statuses and 'win' not in statuses and statuses.isdisjoint(_UNRESOLVED):
            return
        axis = dict(buttons=buttons, price=price(f, target, condition), prediction=None)
        if 'windows' in f:
            axis['windows'] = f['windows']
        axes.append(axis)

    def consider(buttons, frame, score, stop=False):
        # A proved failure for STOP says nothing about continuing this prefix.
        if not stop and not any(r['status'] == 'win' for r in frame['rows']):
            return
        key = digest(buttons)
        if key in checked:
            return
        q = price(frame, target, condition, explain=False)
        if q['status'] == 'fail':
            stats['skipped_stops'] += 1
        elif q['status'] == 'pass':
            verify(key, buttons)
        else:
            rank = q['low'], q['high'], score
            if key not in pending or rank > pending[key][0]:
                pending[key] = rank, buttons

    def expand(buttons, focus, score, parent):
        stats['expanded'] += 1
        frame = probe(buttons, focus, cap)
        statuses = {r['status'] for r in frame['rows']}
        if cap and cap < verify_cap and 'budget' in statuses and not {'menu', 'win'} & statuses:
            frame = probe(buttons, focus, min(verify_cap, 2 * cap))
            stats['retries'] += 1
            statuses = {r['status'] for r in frame['rows']}
        boundary = len(buttons) >= depth or not ({'menu'} | _UNRESOLVED) & statuses
        consider(buttons, frame, score, stop=boundary and bool(statuses & _UNRESOLVED))
        if boundary:
            return None
        actions = [{'button': b} for b in _buttons(frame)]
        if len(focus) < focus_limit:
            pins = proposals(frame, focus, offset=seed + stats['expanded'], condition=condition, stats=stats)
            stats['focus_offered'] += len(pins)
            actions.extend({'focus': pin} for pin in pins)
        if not actions:
            if buttons and 'win' not in statuses:
                consider(buttons, frame, score, stop=True)
            return None
        if 'win' in statuses or (buttons and ('menu' not in statuses or {'budget', 'off_focus'} & statuses)):
            actions.append({'stop': True})
        return _Prefix(buttons, focus, frame, actions, parent, score)

    bare, buttons, seen = [], [], set()
    for i, step in enumerate(steps):
        bare.append(_Prefix(buttons, step['focus'], step['frame'], step['actions'], -i-1, 0., step['chosen']))
        seen.add(_state(buttons, step['focus']))
        action = step['actions'][step['chosen']]
        if 'button' in action:
            buttons = buttons + [action['button']]
    frontier = []
    for layer in range(depth + focus_limit):
        if full():
            break
        width = simulations
        if layer < len(bare):
            root = bare[layer]
            consider(root.buttons, root.frame, root.score)
            frontier.append(root)
            width -= 1
        if not frontier or full():
            break
        if width == 0:
            frontier = []
            continue
        edges = []
        predictions = _predict(policy, config, target, frontier, condition, budget, batch_size, stats)
        for parent, (prior, value) in zip(frontier, predictions, strict=True):
            best = max(prior)
            for i, (action, probability) in enumerate(zip(parent.actions, prior)):
                if i == parent.skip:
                    continue
                # Relative log-prior avoids a penalty merely for having a large menu.
                score = .5 * parent.score + math.log(max(1e-12, value) * max(1e-12, probability / best))
                if 'stop' in action:
                    if probability == best:
                        consider(parent.buttons, parent.frame, score, stop=True)
                    continue
                b, f = parent.buttons, parent.focus
                if 'button' in action:
                    b = b + [action['button']]
                else:
                    f = f + [action['focus']]
                edges.append((score, rng.random(), _state(b, f), b, f, parent.parent, action, probability, value))
        frontier = []
        for score, _, key, b, f, parent, action, probability, value in _diverse(edges, width, seen):
            seen.add(key)
            trace = stats['branches']
            trace.append(dict(parent=parent, action=action, prior=probability, value=value, buttons_sha256=key[0]))
            stats['guided_focus'] += int('focus' in action)
            child = expand(b, f, score, len(trace)-1)
            if child is not None:
                frontier.append(child)
            if full():
                break
    for key in checked:
        pending.pop(key, None)
    stats['pending_candidates'] = len(pending)
    for key, ((low, high, score), b) in _order_pending(pending):
        if full():
            break
        stats['pending_checks'].append(dict(buttons_sha256=key, warm_low=low, warm_high=high, score=score))
        verify(key, b)
    stats['candidates'] = len(checked)
    result['axes'] = sorted(axes, key=_rank)[:top]
    stats['seconds'] = perf_counter() - started
    return result
