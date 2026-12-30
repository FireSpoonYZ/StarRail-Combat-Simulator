"""Synthetic joint histories exercise the backward Retarget conflict and open cutoffs."""

from copy import deepcopy
import unittest

import bridge
from focus import proposals as unchecked
from pins import proposals
from pricing import price
from test_search import DRAW, TARGET


def retarget(occurrence, value=None):
    event = dict(after=5, id=dict(DRAW, kind='Retarget', occurrence=occurrence))
    if value is not None:
        event['value'] = value
    return event


def without_replacement(first):
    values = ['x', 'y', 'z']
    points, rows = [], []
    points.append(dict(retarget(0), candidates=[dict(value=v, probability=1/3) for v in values]))
    for i, a in enumerate(values):
        others = [b for b in values if b != a]
        points.append(dict(retarget(1), candidates=[dict(value=b, probability=.5) for b in others]))
        for j, b in enumerate(others):
            status = 'menu' if first is None or b == first else 'off_focus'
            rows.append(dict(trail=[[0, i], [i+1, j]], w=1/6, at=12 if status == 'menu' else 5, status=status))
    return dict(points=points, rows=rows)


class PinTests(unittest.TestCase):
    def test_backward_pin_always_rejects_the_same_target_without_replacement(self):
        for value in ('x', 'y', 'z'):
            f = without_replacement(value)
            original = deepcopy(f)
            active = [retarget(1, value)]
            self.assertIn(retarget(0, value), unchecked(f, active))
            proposed = proposals(f, active)
            self.assertCountEqual(proposed, [retarget(0, v) for v in 'xyz' if v != value])
            self.assertEqual(f, original)
            plain = without_replacement(None)
            c = {'and': [{'must': dict(retarget(i), values=[value])} for i in (0, 1)]}
            self.assertEqual(price(plain, TARGET, c)['evidence'], [0., 0.])

    def test_unknown_cutoff_same_position_can_still_rescue_a_combination(self):
        for status in ('budget', 'unknown', 'off_focus'):
            f = without_replacement('x')
            f['rows'].append(dict(trail=[[0, 0]], w=0., at=5, status=status))
            active = [retarget(1, 'x')]
            self.assertIn(retarget(0, 'x'), proposals(f, active))
            f['rows'][-1]['at'] = 6
            self.assertNotIn(retarget(0, 'x'), proposals(f, active))

    def test_positive_support_underflow_and_ordered_id_are_not_lost(self):
        f = without_replacement('x')
        for row in f['rows']:
            row['w'] = 0.
        active = [retarget(1, 'x')]
        active[0]['id'] = dict(reversed(active[0]['id'].items()))
        self.assertCountEqual(proposals(f, active), [retarget(0, v) for v in 'yz'])
        self.assertCountEqual([proposals(f, active, 1, offset=i)[0] for i in (1, 2)],
                              [retarget(0, v) for v in 'yz'])

    def test_condition_expression_absent_and_future_events(self):
        f = without_replacement(None)
        future = dict(retarget(2), after=13, values=['b'])
        missing = dict(future, after=12)
        c = {'and': [{'must': future}, {'if': missing}, {'or': [
            {'not': {'must': dict(retarget(0), values=['x'])}}, {'must': missing}]}]}
        before = deepcopy(c)
        self.assertNotIn(retarget(0, 'x'), proposals(f, [], condition=c))
        self.assertIn(retarget(0, 'y'), proposals(f, [], condition=c))
        self.assertEqual(proposals(f, [], condition={'must': missing}), [])
        self.assertEqual(c, before)

    def test_hard_condition_and_pin_disagree_even_if_other_details_unresolved(self):
        f = without_replacement('y')
        f['rows'].append(dict(status='unknown', at=0, w=.1, trail=[]))
        c = {'must': dict(retarget(0), values=['x'])}
        self.assertEqual(proposals(f, [retarget(1, 'y')], condition=c), [retarget(0, 'x')])
        self.assertEqual(proposals(f, [retarget(0, 'z')], condition=c), [])


if __name__ == '__main__':
    unittest.main()
