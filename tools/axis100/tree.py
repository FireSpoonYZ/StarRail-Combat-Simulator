"""Open-loop, batched PUCT. Zero simulations follows one network argmax path only."""

from dataclasses import dataclass, field
import math
import random
from time import perf_counter

import bridge
from pins import proposals
from pricing import price, validate_condition
from records import digest
from search import _buttons, _key, _normalize, _rank, _UNRESOLVED


@dataclass(slots=True)
class _Node:
    buttons: list
    focus: list
    frame: dict | None
    actions: list
    statuses: set
    stop: float
    estimate: float
    prediction: dict | None = None
    prior: list = field(default_factory=list)
    children: dict = field(default_factory=dict)
    closed: set = field(default_factory=set)
    visits: list = field(init=False)
    totals: list = field(init=False)
    best: list = field(init=False)

    def __post_init__(self):
        self.visits = [0] * len(self.actions)
        self.totals = [0.] * len(self.actions)
        self.best = [0.] * len(self.actions)

    def pick(self, rng, last):
        # A fresh child with no prior is waiting in this batch. Never count its evaluation twice.
        choices = [i for i in range(len(self.actions)) if i not in self.closed
                   and (i not in self.children or self.children[i].prior)]
        if not choices:
            return None
        if self.stop >= 2 and len(self.actions) - 1 in choices and 'stop' in self.actions[-1]:
            return len(self.actions) - 1
        if last and 'menu' in self.statuses and 'win' not in self.statuses:
            buttons = [i for i in choices if 'button' in self.actions[i]]
            if buttons and not any(n for a, n in zip(self.actions, self.visits) if 'button' in a):
                choices = buttons
        scale = 1.5 * math.sqrt(1 + sum(self.visits))

        def score(i):
            n = self.visits[i]
            q = self.totals[i] / n if n else self.estimate
            return q + scale * self.prior[i] / (1 + n), rng.random()

        return max(choices, key=score)

    def improved(self):
        best = max(self.best)
        if best >= 2:
            return _normalize([n if b == best else 0 for n, b in zip(self.visits, self.best)])
        return _normalize([n * math.exp(4 * total / n) if n else 0
                           for n, total in zip(self.visits, self.totals)])


def _backup(path, reward, closed):
    for parent, edge in reversed(path):
        parent.totals[edge] += reward
        parent.best[edge] = max(parent.best[edge], reward)
        if closed:
            parent.closed.add(edge)
            closed = len(parent.closed) == len(parent.actions)


def solve(kernel, config, target, policy, *, condition=None, simulations=32, depth=20,
          cap=32, top=3, verify_cap=4096, seed=0, train=False, focus_limit=2, batch_size=8):
    """Roll one shared prefix across every world. Only a no-focus cold replay can certify it."""
    start = perf_counter()
    validate_condition(condition)
    budget = dict(simulations=simulations, depth=depth, cap=cap, verify_cap=verify_cap, focus_limit=focus_limit)
    for name, n in dict(budget, top=top, batch_size=batch_size).items():
        if type(n) is not int or n < int(name in ('top', 'batch_size')):
            raise ValueError(f'invalid {name}')
    if (type(target['alpha']) not in (float, int) or not 0 < target['alpha'] <= 1
            or type(target['av']) not in (float, int) or not 0 <= target['av'] < math.inf
            or type(target['cycles']) is not int or not 0 <= target['cycles'] < 2 ** 64):
        raise ValueError('invalid target')
    rng = random.Random(seed)
    stats = dict(budget, top=top, seed=seed, train=train, batch_size=batch_size, trace=[],
                 focus_offered=0, focus_rejected=0, focus_visits=0, focus_chosen=0,
                 probes=0, expanded=0, retries=0, verified=0, chances=0, submitted=0,
                 resumed=0, replayed=0, kernel_seconds=0., probe_seconds=0., warm_unconfirmed=0,
                 inference_seconds=0., encode_seconds=0., model_calls=0, model_samples=0,
                 max_batch=0, simulations_run=0, selected=None)
    kernel.load(config)
    stats['load_seconds'] = perf_counter() - start
    checked, cold_frames = {}, {}
    steps, maxima = [], []

    def probe(buttons, focus, limit, cold=False):
        before = perf_counter()
        frame = kernel.probe(buttons, cap=limit, focus=focus, detail=True, cold=cold)
        stats['probe_seconds'] += perf_counter() - before
        counters = frame.get('stats', {})
        stats['probes'] += 1
        stats['verified'] += int(cold)
        stats['kernel_seconds'] += counters.get('seconds', 0.)
        for key in ('chances', 'submitted', 'resumed', 'replayed'):
            stats[key] += counters.get(key, 0)
        return frame

    def verify(buttons, warm_win=False):
        key = _key(buttons)
        if key in checked:
            return checked[key]
        frame = probe(buttons, [], verify_cap, cold=True)
        statuses = {r['status'] for r in frame['rows']}
        if 'off_focus' in statuses:
            raise ValueError('unlocked replay returned off_focus')
        if train:
            cold_frames[key] = {k: frame[k] for k in ('points', 'rows')}
        axis = None
        if warm_win and 'win' not in statuses:
            stats['warm_unconfirmed'] += 1
        if 'menu' not in statuses or 'win' in statuses or not statuses.isdisjoint(_UNRESOLVED):
            q = price(frame, target, condition)
            axis = dict(buttons=buttons, price=q, prediction=None)
            if 'windows' in frame:
                axis['windows'] = frame['windows']
        checked[key] = axis
        return axis

    def reward(axis):
        if axis is None:
            return 0.
        q = axis['price']
        if q['status'] == 'pass':
            return 2 + (target['av'] - q['av']) / (target['av'] + 1) + .05 * q['low']
        return q['low']

    def expand(buttons, focus):
        stats['expanded'] += 1
        limit = cap
        while True:
            frame = probe(buttons, focus, limit)
            statuses = {r['status'] for r in frame['rows']}
            if ('budget' not in statuses or {'menu', 'win'} & statuses
                    or limit >= min(4 * cap, verify_cap)):
                break
            limit = min(2 * limit, verify_cap)
            stats['retries'] += 1
        win = 'win' in statuses
        stop = reward(verify(buttons, True)) if win and simulations else 0.
        actions = []
        if len(buttons) < depth and ('menu' in statuses or statuses & _UNRESOLVED):
            actions = [{'button': b} for b in _buttons(frame)]
            if len(focus) < focus_limit:
                pins = proposals(frame, focus, offset=seed + stats['expanded'], condition=condition, stats=stats)
                stats['focus_offered'] += len(pins)
                actions.extend({'focus': pin} for pin in pins)
            if actions and (win or (buttons and ('menu' not in statuses or {'budget', 'off_focus'} & statuses))):
                actions.append({'stop': True})
        return _Node(buttons, focus, frame if actions else None, actions, statuses, stop, stop)

    def infer(nodes):
        if policy is None:
            for node in nodes:
                node.prior = [1 / len(node.actions)] * len(node.actions)
                node.estimate = max(node.stop, .5)
        else:
            before = perf_counter()
            samples = [policy.encode(config, target, n.buttons, n.frame, n.actions, n.focus,
                                     condition=condition, budget=budget) for n in nodes]
            stats['encode_seconds'] += perf_counter() - before
            before = perf_counter()
            outputs = policy.predict_batch(samples)
            stats['inference_seconds'] += perf_counter() - before
            stats['model_calls'] += 1
            stats['model_samples'] += len(samples)
            stats['max_batch'] = max(stats['max_batch'], len(samples))
            for node, (weights, p, av) in zip(nodes, outputs, strict=True):
                if len(weights) != len(node.actions) or not (0 <= p <= 1 and 0 <= av < math.inf):
                    raise ValueError('invalid policy prediction')
                node.prior = _normalize(weights)
                node.prediction = dict(p=p, av=av)
                value = p * (1 + (target['av'] + 1) / (target['av'] + 1 + av)) / 2
                node.estimate = max(node.stop, value)
        if not train:
            for node in nodes:
                node.frame = None

    def descend(parent, edge):
        if edge not in parent.children:
            action = parent.actions[edge]
            if 'button' in action:
                child = expand(parent.buttons + [action['button']], parent.focus)
            else:
                child = expand(parent.buttons, parent.focus + [action['focus']])
            parent.children[edge] = child
        return parent.children[edge]

    def search(root):
        count = 0
        while count < simulations:
            pending, paths = [], []
            while count < simulations and len(pending) < batch_size:
                node, path = root, []
                while True:
                    edge = node.pick(rng, not path and simulations >= 2 and count + 1 == simulations)
                    if edge is None:
                        break
                    path.append((node, edge))
                    if 'stop' in node.actions[edge]:
                        node.stop = reward(verify(node.buttons))
                        break
                    node = descend(node, edge)
                    if not node.prior:
                        break
                if edge is None:
                    break
                # Pending paths get a virtual zero reward until the shared forward pass returns.
                for parent, i in path:
                    parent.visits[i] += 1
                    stats['focus_visits'] += int('focus' in parent.actions[i])
                count += 1
                if 'stop' in path[-1][0].actions[path[-1][1]]:
                    _backup(path, node.stop, True)
                elif not node.actions:
                    _backup(path, node.estimate, True)
                else:
                    pending.append(node)
                    paths.append(path)
            if not pending:
                break
            infer(pending)
            for leaf, path in zip(pending, paths):
                _backup(path, leaf.estimate, False)
        stats['simulations_run'] += count

    node = expand([], [])
    if node.actions:
        infer([node])
    stats['root_actions'] = len(node.actions)
    stats['root_prediction'] = node.prediction
    while node.actions:
        prior = node.prior
        argmax = max(range(len(prior)), key=lambda i: (prior[i], rng.random()))
        pi = None
        if len(prior) > 1:
            maxima.append(prior[argmax])
            if simulations:
                if train and policy is not None:
                    noise = _normalize([rng.gammavariate(.3, 1) for _ in prior])
                    node.prior = [.75 * p + .25 * r for p, r in zip(prior, noise)]
                search(node)
                pi = node.improved()
        chosen = argmax if pi is None else max(range(len(pi)), key=lambda i: (pi[i], rng.random()))
        action = node.actions[chosen]
        visits = node.visits if any(node.visits) else None
        stats['trace'].append(dict(action=action, chosen=chosen, argmax=argmax, size=len(prior),
                                   prior=prior[chosen], max_prior=prior[argmax], search_prior=node.prior[chosen],
                                   pi=None if pi is None else pi[chosen], visits=None if visits is None else visits[chosen],
                                   buttons_sha256=digest(node.buttons)))
        if train:
            steps.append(dict(frame=node.frame, actions=node.actions, chosen=chosen, focus=node.focus,
                              pi=pi, visits=visits))
        if 'stop' in action:
            break
        stats['focus_chosen'] += int('focus' in action)
        node = descend(node, chosen)
        if node.actions and not node.prior:
            infer([node])

    stats['selected_buttons'] = len(node.buttons)
    stats['selected_buttons_sha256'] = digest(node.buttons)
    stats['mean_max_prior'] = math.fsum(maxima) / len(maxima) if maxima else None
    stats['truncated'] = 'menu' in node.statuses and 'win' not in node.statuses and len(node.buttons) == depth
    selected = None
    if node.statuses & _UNRESOLVED or not stats['truncated']:
        selected = verify(node.buttons, 'win' in node.statuses)
    if selected is not None:
        if not simulations:
            selected['prediction'] = stats['root_prediction']
        q = selected['price']
        stats['selected'] = {k: q[k] for k in ('status', 'low', 'high', 'unknown', 'has_unknown', 'av', 'unknown_by_status')}
        stats['selected']['buttons_sha256'] = stats['selected_buttons_sha256']
    stats['candidates'] = len(checked)
    axes = sorted((a for a in checked.values() if a is not None), key=_rank)
    report = dict(config=config, target=target, condition=condition, axes=axes[:top], stats=stats)
    if train:
        report.update(steps=steps, buttons=node.buttons, cold=cold_frames.get(_key(node.buttons)), budget=budget,
                      price=None if selected is None else dict(selected['price'], explanation=None))
    stats['seconds'] = perf_counter() - start
    return report
