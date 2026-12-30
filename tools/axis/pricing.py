"""Exact pricing of one fixed button string over the kernel's full history partition."""

from collections import defaultdict
from fractions import Fraction
import json
import math


_UNRESOLVED = ("unknown", "budget", "off_focus")
_STATUSES = {"win", "loss", "menu", "illegal", "early", *_UNRESOLVED}
_KINDS = {"Crit", "ByRandomChance", "ModifierChance", "RandomConfig", "Retarget",
          "Bounce", "TargetShuffle", "EnemyTarget", "SetDynamicValueByRandom", "RandomSelectInTargetList"}


def _uint(n):
    return type(n) is int and 0 <= n < 2**64


def _number(n):
    return type(n) in (int, float) and n >= 0 and math.isfinite(n)


def _event(point):
    identity = point.get("id")
    if not _uint(point.get("after")) or not isinstance(identity, dict):
        raise ValueError("event needs after and id")
    return point["after"], json.dumps(identity, sort_keys=True, separators=(",", ":"), allow_nan=False)


def _check_id(event):
    unsigned = {"attack", "spawn", "target_spawn", "occurrence"}
    if (event.keys() != unsigned | {"kind", "wave", "turn", "actor", "ability", "path", "target"}
            or not all(_uint(event[k]) for k in unsigned)
            or type(event["wave"]) is not int or not -(2**31) <= event["wave"] < 2**31
            or type(event["turn"]) is not int or not -(2**63) <= event["turn"] < 2**63
            or not all(isinstance(event[k], str) for k in ("kind", "actor", "ability"))
            or event["kind"] not in _KINDS
            or not isinstance(event["path"], list) or not all(map(_uint, event["path"]))
            or not isinstance(event["target"], (str, type(None)))):
        raise ValueError("expected the complete RandomId from a probe point")


def _compile(condition):
    if not isinstance(condition, dict) or len(condition) != 1:
        raise ValueError("condition must contain exactly one operator")
    op, spec = next(iter(condition.items()))
    if op == "not":
        return op, _compile(spec)
    if op in ("and", "or"):
        if not isinstance(spec, list) or not spec:
            raise ValueError(f"{op} expects a nonempty list of conditions")
        return op, [_compile(child) for child in spec]
    if op not in ("must", "if") or not isinstance(spec, dict) or spec.keys() != {"after", "id", "values"}:
        raise ValueError("expected must/if with after, id and values")
    key = _event(spec)
    _check_id(spec["id"])
    values = spec["values"]
    if not isinstance(values, list) or not values or not all(isinstance(v, str) for v in values):
        raise ValueError("values must be a nonempty string list")
    return op, (key, set(values))


def validate_condition(condition) -> None:
    if condition is not None:
        _compile(condition)


def _holds(expr, history, unresolved_at):
    op, spec = expr
    if op == "not":
        value = _holds(spec, history, unresolved_at)
        return None if value is None else not value
    if op in ("and", "or"):
        decisive = op == "or"
        result = not decisive
        for child in spec:
            value = _holds(child, history, unresolved_at)
            if value is decisive:
                return decisive
            if value is None:
                result = None
        return result
    key, values = spec
    if key in history:
        return history[key] in values
    # After a cutoff, a draw at this button count (or later) may still occur.
    if unresolved_at is not None and key[0] >= unresolved_at:
        return None
    return op == "if"


def _distribution(point):
    values, weights = [], []
    for candidate in point["candidates"]:
        value, p = candidate["value"], candidate["probability"]
        if not isinstance(value, str) or not _number(p):
            raise ValueError("invalid candidate value or weight")
        values.append(value)
        weights.append(Fraction.from_float(float(p)))
    total = sum(weights)
    if not total or len(set(values)) != len(values):
        raise ValueError("empty distribution or duplicate value")
    choices = [(v, w / total) for v, w in zip(values, weights)]
    return (_event(point), dict(choices)), choices


def _histories(frame):
    points = [_distribution(point) for point in frame["points"]]
    root = {}
    total = 0
    for row in frame["rows"]:
        at = row["at"]
        if not _uint(at) or row["status"] not in _STATUSES:
            raise ValueError("invalid history position or status")
        history = {}
        mass, node, previous = Fraction(1), root, 0
        for index, pick in row["trail"]:
            if not _uint(index) or index >= len(points):
                raise ValueError("invalid point index")
            draw, candidates = points[index]
            key = draw[0]
            if not _uint(pick) or pick >= len(candidates) or not candidates[pick][1]:
                raise ValueError("invalid or zero-weight outcome")
            if key in history or not previous <= key[0] <= at:
                raise ValueError("repeated or out-of-order random event")
            previous = key[0]
            value, probability = candidates[pick]
            history[key] = value
            # Each shared prefix has exactly one next draw or one terminal row.
            if node.setdefault(None, draw) != draw:
                raise ValueError("inconsistent history prefix")
            if value not in node:
                node[value] = mass * probability, {}
            mass, node = node[value]
        if node:
            raise ValueError("duplicate or overlapping histories")
        node[None] = None
        # w is a diagnostic f64 product, never used to decide a threshold.
        if not _number(row["w"]) or not math.isclose(row["w"], float(mass), rel_tol=1e-10, abs_tol=1e-320):
            raise ValueError("history weight does not match its draws")
        total += mass
        yield row, history, mass
    if total != 1:
        raise ValueError("histories do not partition unit mass")


def price(frame: dict, target: dict, condition: dict | None = None, *, explain: bool = True) -> dict:
    """Compare exact, normalized binary64 draw weights to the requested decimal alpha."""
    if (not _number(target.get("alpha")) or not 0 < target["alpha"] <= 1
            or not _number(target.get("av")) or not _uint(target.get("cycles"))):
        raise ValueError("invalid target")
    alpha = Fraction(str(target["alpha"]))
    expr = _compile(condition) if condition is not None else None
    low = uncertain = natural = evidence = possible = Fraction(0)
    unresolved = dict.fromkeys(_UNRESOLVED, Fraction(0))
    clocks = defaultdict(Fraction)
    support = []
    complete = explain and all(r["status"] not in _UNRESOLVED for r in frame["rows"])
    for row, history, mass in _histories(frame):
        pending = row["status"] in _UNRESOLVED
        holds = True if expr is None else _holds(expr, history, row["at"] if pending else None)
        if holds is True:
            evidence += mass
        elif holds is None:
            possible += mass
        success = False
        if pending:
            unresolved[row["status"]] += mass
            if holds is not False:
                uncertain += mass
        elif row["status"] == "win":
            av, turns = row["av"], row["turns"]
            if not _number(av) or not isinstance(turns, list) or not turns or not all(map(_uint, turns)):
                raise ValueError("winning history needs raw AV and native cycles")
            if sum(turns) <= target["cycles"]:
                if holds:
                    clocks[av, tuple(turns)] += mass
                if av <= target["av"]:
                    natural += mass
                    if holds:
                        low += mass
                        success = True
        if complete:
            support.append((history, success))
    high = low + uncertain
    unknown = sum(unresolved.values())
    times, cumulative, clock = [], Fraction(0), None
    for (av, turns), mass in sorted(clocks.items()):
        times.append({"av": av, "turns": list(turns), "mass": float(mass)})
        cumulative += mass
        if clock is None and cumulative >= alpha and av <= target["av"]:
            clock = av
    return {
        "status": "pass" if low >= alpha else "fail" if high < alpha else "unknown",
        "low": float(low), "high": float(high), "unknown": float(unknown), "has_unknown": bool(unknown),
        "av": clock,
        "unknown_by_status": {status: float(weight) for status, weight in unresolved.items()},
        "natural": [float(natural), float(natural + unknown)],
        "evidence": [float(evidence), float(evidence + possible)],
        "conditional": float(low / evidence) if evidence and not possible and not uncertain else None,
        "times": times,
        "explanation": _explain(support) if complete else None,
    }


def _cover(terms, required):
    """Drop a term whenever the remaining bitsets still cover every required row."""
    suffix = [0]
    for _, mask in reversed(terms):
        suffix.append(suffix[-1] | mask)
    if required & ~suffix[-1]:
        raise ValueError("random histories do not distinguish outcomes")
    kept = []
    for term, mask in terms:
        suffix.pop()
        if required & ~suffix[-1]:
            kept.append(term)
            required &= ~mask
    return kept


def _explain(support):
    """Irredundant DNF on the complete support, not a global minimum formula."""
    wins = [i for i, (_, success) in enumerate(support) if success]
    if not wins or len(wins) == len(support):
        return {"events": [], "any_of": [[]] if wins else []}
    keys = dict.fromkeys(key for history, _ in support for key in history)
    # Bound certificate work independently of the probability calculation.
    if len(keys) * len(support) > 65536:
        return None
    masks = defaultdict(int)
    for i, (history, _) in enumerate(support):
        for key in keys:
            masks[key, history.get(key)] |= 1 << i
    success = sum(1 << i for i in wins)
    failures = ((1 << len(support)) - 1) ^ success
    clauses, covered = [], 0
    for i in wins:
        if covered & (1 << i):
            continue
        history = support[i][0]
        literals = [(key, history.get(key)) for key in reversed(keys)]
        # A sufficient clause must exclude every failure, including missing draws.
        clause = _cover([(lit, ~masks[lit]) for lit in literals], failures)
        match = success
        for lit in clause:
            match &= masks[lit]
        clauses.append((clause, match))
        covered |= match
    indices = {}
    alternatives = [[[indices.setdefault(key, len(indices)), value] for key, value in reversed(clause)]
                    for clause in _cover(clauses, success)]
    return {"events": [{"after": after, "id": json.loads(identity)} for after, identity in indices],
            "any_of": alternatives}
