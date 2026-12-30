"""Open-loop PUCT. A node is a single bound input string, never a policy per history."""

from dataclasses import dataclass, field
from hashlib import sha256
import json
import math
import random
from time import perf_counter

from focus import proposals
from pricing import price, validate_condition


_UNRESOLVED = {"unknown", "budget", "off_focus"}


def _key(value):
    return json.dumps(value, sort_keys=True, separators=(",", ":"))


def _normalize(weights):
    total = math.fsum(weights)
    if not math.isfinite(total) or total <= 0 or any(x < 0 for x in weights):
        raise ValueError("invalid action weights")
    return [x / total for x in weights]


def _buttons(frame):
    # Union, not intersection: a legal fixed string need not succeed in every world.
    # The next probe charges all incompatible histories against the original mass.
    menus = dict.fromkeys(r["view"] for r in frame["rows"] if r["status"] == "menu")
    return list({_key(b): b for i in menus for b in frame["menus"][i]}.values())


def _progress(frame):
    """Public exploration signal only; never used to price an axis or label a value."""
    scores = []
    for view in frame["views"]:
        enemies = [u for u in view.get("units", ()) if u["is_enemy"]]
        hp = sum(u["hp"] for u in enemies)
        maximum = sum(u["max_hp"] for u in enemies)
        wave = max(1, view["anchor"]["wave"])
        scores.append(1 - (hp / maximum if maximum else 1) / wave)
    return math.fsum(r["w"] * scores[r["view"]] for r in frame["rows"] if r["status"] == "menu")


def _rank(axis):
    q = axis["price"]
    return (q["status"] != "pass", q["av"] if q["status"] == "pass" else math.inf,
            -q["low"], -q["high"], len(axis["buttons"]))


@dataclass(slots=True)
class _Node:
    buttons: list
    focus: list
    frame: dict | None
    actions: list
    prior: list
    estimate: float
    stop: float
    has_win: bool
    has_menu: bool
    unresolved: bool
    prediction: dict | None
    children: dict = field(default_factory=dict)
    visits: list = field(init=False)
    totals: list = field(init=False)
    best: list = field(init=False)

    def __post_init__(self):
        self.visits = [0] * len(self.actions)
        self.totals = [0.0] * len(self.actions)
        self.best = [0.0] * len(self.actions)

    def select(self, rng, diversify, last):
        # At small budgets, a large pin menu can otherwise consume every simulation.
        if last and self.has_menu and not self.has_win:
            buttons = [i for i, a in enumerate(self.actions) if "button" in a]
            if not any(self.visits[i] for i in buttons):
                return max(buttons, key=lambda i: (self.prior[i], rng.random()))
        if self.stop >= 2 and not self.visits[-1]:
            return len(self.actions) - 1  # Preserve the already witnessed stop before extending.
        if diversify and max(self.best) >= 2 and 0 in self.visits:
            return max((i for i, n in enumerate(self.visits) if not n),
                       key=lambda i: (self.prior[i], rng.random()))
        scale = 1.5 * math.sqrt(1 + sum(self.visits))

        def ucb(i):
            n = self.visits[i]
            q = self.totals[i] / n if n else self.estimate
            return q + scale * self.prior[i] / (1 + n), rng.random()

        return max(range(len(self.actions)), key=ucb)

    def improved(self):
        # A witnessed pass is preferable to any number of promising partial prefixes.
        best = max(self.best)
        if best >= 2:
            return _normalize([n if b == best else 0 for n, b in zip(self.visits, self.best)])
        # Break flat visit counts at small budgets using backed-up search utilities.
        weights = [n * math.exp(4 * total / n) if n else 0
                   for n, total in zip(self.visits, self.totals)]
        if self.has_menu and not self.has_win and "stop" in self.actions[-1]:
            weights[-1] *= .5  # Speculative stop, not a witnessed winner.
        return _normalize(weights)


def solve(kernel, config, target, policy, *, condition=None, simulations=32, depth=20,
          cap=32, top=3, verify_cap=4096, seed=0, train=False, focus_limit=2):
    """Roll the root after each decision; zero simulations is one greedy policy run."""
    started = perf_counter()
    validate_condition(condition)
    for name, n in dict(simulations=simulations, depth=depth, cap=cap, top=top,
                        verify_cap=verify_cap, focus_limit=focus_limit).items():
        if type(n) is not int or n < (1 if name == "top" else 0):
            raise ValueError(f"invalid {name}")
    if not (0 < target["alpha"] <= 1 and 0 <= target["av"] < math.inf
            and type(target["cycles"]) is int and target["cycles"] >= 0):
        raise ValueError("invalid target")
    rng = random.Random(seed)
    stats = dict(simulations=simulations, depth=depth, cap=cap, top=top, verify_cap=verify_cap,
                 seed=seed, train=train, focus_limit=focus_limit, focus_offered=0, focus_visits=0,
                 focus_chosen=0, probes=0, expanded=0, retries=0, verified=0, chances=0, submitted=0,
                 resumed=0, replayed=0, kernel_seconds=0.0)
    kernel.load(config)
    candidates = {}
    warm_wins = set()
    trajectory = []
    max_priors = []

    def probe(buttons, focus, budget, cold=False):
        frame = kernel.probe(buttons, focus=focus, cap=budget, cold=cold, detail=True)
        counters = frame.get("stats", {})
        stats["probes"] += 1
        if cold:
            stats["verified"] += 1
        for key in ("chances", "submitted", "resumed", "replayed"):
            stats[key] += counters.get(key, 0)
        stats["kernel_seconds"] += counters.get("seconds", 0.0)
        return frame

    def expand(buttons, focus):
        stats["expanded"] += 1
        budget = cap
        while True:
            frame = probe(buttons, focus, budget)
            statuses = {r["status"] for r in frame["rows"]}
            if ("budget" not in statuses or "menu" in statuses or "win" in statuses
                    or budget >= min(4 * cap, verify_cap)):
                break
            budget = min(2 * budget, verify_cap)
            stats["retries"] += 1
        win = "win" in statuses
        menu = "menu" in statuses
        unresolved = statuses & _UNRESOLVED
        stop = 0.0
        if win:
            warm_wins.add(_key(buttons))
        if win and simulations:
            q = price(frame, target, condition, explain=False)
            stop = q["low"]
            if q["status"] == "pass":
                stop = 2 + (target["av"] - q["av"]) / (target["av"] + 1) + .05 * stop
            candidates[_key(buttons)] = buttons
        actions = []
        if len(buttons) < depth and (menu or unresolved):
            actions = [{"button": b} for b in _buttons(frame)]
            if len(focus) < focus_limit:
                pins = proposals(frame, focus, offset=seed + stats["expanded"])
                stats["focus_offered"] += len(pins)
                actions.extend({"focus": pin} for pin in pins)
            # A pinned-out world can already be won; STOP requests a no-pin replay.
            if actions and (win or (buttons and (not menu or statuses & {"budget", "off_focus"}))):
                actions.append({"stop": True})
        prior = []
        prediction = None
        estimate = stop
        if actions:
            network = 0.0
            if policy is None:
                prior = [1 / len(actions)] * len(actions)
            else:
                weights, p, av = policy.predict(config, target, buttons, frame, actions, focus)
                if len(weights) != len(actions) or not (0 <= p <= 1 and 0 <= av < math.inf):
                    raise ValueError("invalid policy prediction")
                prior = _normalize(weights)
                prediction = {"p": p, "av": av}
                network = p * (1 + (target["av"] + 1) / (target["av"] + 1 + av)) / 2
            if simulations:
                estimate = max(stop, .4 * network + .6 * _progress(frame))
        return _Node(buttons, focus, frame if train else None, actions, prior, estimate,
                     stop, win, menu, bool(unresolved), prediction)

    def descend(node, i):
        if i not in node.children:
            action = node.actions[i]
            if "button" in action:
                child = expand(node.buttons + [action["button"]], node.focus)
            else:
                # Pins are branch-local search hints. Backtracking restores all histories.
                child = expand(node.buttons, node.focus + [action["focus"]])
            node.children[i] = child
        return node.children[i]

    def simulate(node, last):
        path = []
        while True:
            i = node.select(rng, len(candidates) < top, last and not path)
            path.append((node, i))
            action = node.actions[i]
            if "stop" in action:
                reward = node.stop
                break
            if "focus" in action:
                stats["focus_visits"] += 1
            fresh = i not in node.children
            node = descend(node, i)
            if fresh or not node.actions:
                reward = node.estimate
                break
        for parent, i in path:
            parent.visits[i] += 1
            parent.totals[i] += reward
            parent.best[i] = max(parent.best[i], reward)

    node = expand([], [])
    stats["root_actions"] = len(node.actions)
    stats["root_prediction"] = node.prediction
    while node.actions:
        if len(node.actions) > 1:
            max_priors.append(max(node.prior))
        if simulations and len(node.actions) > 1:
            if train:
                noise = _normalize([rng.gammavariate(.3, 1) for _ in node.actions])
                node.prior = [.75 * p + .25 * r for p, r in zip(node.prior, noise)]
            for step in range(simulations):
                simulate(node, simulations >= 2 and step == simulations - 1)
            pi = node.improved()
        else:
            pi = node.prior
        chosen = max(range(len(pi)), key=lambda i: (pi[i], rng.random()))
        if train and policy is not None:
            encoded = policy.encode(config, target, node.buttons, node.frame, node.actions, node.focus)
            trajectory.append((encoded, pi))
        action = node.actions[chosen]
        if "stop" in action:
            break
        if "focus" in action:
            stats["focus_chosen"] += 1
        node = descend(node, chosen)

    stats["selected_buttons"] = len(node.buttons)
    stats["mean_max_prior"] = math.fsum(max_priors) / len(max_priors) if max_priors else None
    stats["truncated"] = node.has_menu and not node.has_win and len(node.buttons) == depth
    selected = _key(node.buttons)
    # At the depth boundary a pin or a split cap can still hide a terminal winner.
    if node.unresolved or not stats["truncated"]:
        candidates[selected] = node.buttons
    stats["candidates"] = len(candidates)
    stats["warm_unconfirmed"] = 0
    stats["selected"] = None
    axes = []
    p_label = av_label = None
    for key, buttons in candidates.items():
        frame = probe(buttons, [], verify_cap, cold=True)
        statuses = {r["status"] for r in frame["rows"]}
        if "win" not in statuses:
            if key in warm_wins:
                stats["warm_unconfirmed"] += 1
            # A pin can hide a winner, but cold replay may also have less split budget.
            if "menu" in statuses and statuses.isdisjoint(_UNRESOLVED):
                continue
        q = price(frame, target, condition)
        axis = dict(buttons=buttons, price=q, prediction=None if simulations else stats["root_prediction"])
        if "windows" in frame:
            axis["windows"] = frame["windows"]
        axes.append(axis)
        if key == selected:
            # The cold-sorted first result can be a sibling, not the self-play path.
            digest = sha256(json.dumps(buttons, sort_keys=True, allow_nan=False).encode()).hexdigest()
            stats["selected"] = {"buttons_sha256": digest, **{name: q[name] for name in (
                "status", "low", "high", "unknown", "av", "unknown_by_status")}}
            if not q["unknown"] and statuses.isdisjoint(_UNRESOLVED):
                p_label = q["low"]
                av_label = q["av"] if q["status"] == "pass" else None
    axes.sort(key=_rank)
    report = dict(config=config, target=target, condition=condition, axes=axes[:top], stats=stats)
    if train:
        report["samples"] = [(encoded, pi, p_label, av_label) for encoded, pi in trajectory]
    stats["seconds"] = perf_counter() - started
    return report
