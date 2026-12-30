"""Search-only choices for the discrete draws exposed by the current probe."""

from collections import defaultdict, deque
from itertools import cycle, islice
import json


def _event(point):
    return point["after"], json.dumps(point["id"], sort_keys=True)


def _interleave(groups):
    pending = deque(map(iter, groups))
    while pending:
        group = pending.popleft()
        if (item := next(group, None)) is not None:
            yield item
            pending.append(group)


def _choices(point, values):
    for value in values:
        yield {"after": point["after"], "id": point["id"], "value": value}


def proposals(frame: dict, focus, limit: int = 16, *, offset: int = 0) -> list[dict]:
    """Rotate a bounded menu across kinds, events and values, not by natural odds.

    One event may have several conditional distributions. Only union the support
    here; keep every history's own probabilities in the frame for verification.
    """
    if limit <= 0:
        return []
    pinned = {_event(pin) for pin in focus}
    events = {}
    for point in frame["points"]:
        key = _event(point)
        if key in pinned:
            continue
        _, values = events.setdefault(key, (point, {}))
        for candidate in point["candidates"]:
            if 0 < candidate["probability"] <= 1:
                values[candidate["value"]] = None

    by_kind = defaultdict(list)
    size = 0
    for point, values in reversed(events.values()):
        if len(values) > 1:  # A singleton cannot narrow any history.
            by_kind[point["id"]["kind"]].append(_choices(point, values))
            size += len(values)
    if not size:
        return []
    choices = _interleave(_interleave(group) for group in by_kind.values())
    start = offset % size
    return list(islice(cycle(choices), start, start + min(size, limit)))
