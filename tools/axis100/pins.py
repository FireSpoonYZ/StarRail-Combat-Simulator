"""Offer a temporary draw only if the observed joint support has not ruled it out."""

import bridge
from focus import proposals as _rotating_menu
from pricing import _compile, _event, _holds


def _compatible(key, value, history, cutoff):
    if key in history:
        return history[key] == value
    return cutoff is not None and key[0] >= cutoff


def _support(frame, focus):
    points = [(_event(p), p['candidates']) for p in frame['points']]
    pins = [(_event(pin), pin['value']) for pin in focus]
    for row in frame['rows']:
        # The kernel includes even positive histories whose diagnostic f64 w underflows to zero.
        history = {points[i][0]: points[i][1][j]['value'] for i, j in row['trail']}
        cutoff = None
        if row['status'] in ('unknown', 'budget', 'off_focus'):
            cutoff = row['at']
        elif row['status'] == 'menu':
            cutoff = row['at'] + 1  # Later buttons can still satisfy a future hard condition.
        if all(_compatible(k, v, history, cutoff) for k, v in pins):
            history.update(pins)
            yield history, cutoff


def proposals(frame, focus, limit=16, *, offset=0, condition=None, stats=None):
    """Filter only impossible co-occurrences. A pin never changes the cold condition."""
    if limit <= 0 or not focus and condition is None:
        return _rotating_menu(frame, focus, limit, offset=offset)
    expr = _compile(condition) if condition is not None else None
    support = list(_support(frame, focus))
    size = sum(len(p['candidates']) for p in frame['points'])
    result = []
    for pin in _rotating_menu(frame, focus, size, offset=offset):
        key, value = _event(pin), pin['value']
        for history, cutoff in support:
            if not _compatible(key, value, history, cutoff):
                continue
            if expr is None or _holds(expr, history | {key: value}, cutoff) is not False:
                result.append(pin)
                break
        else:
            if stats is not None:
                stats['focus_rejected'] += 1
        if len(result) == limit:
            break
    return result
