"""Exercise the resident JSON-lines protocol without game data or a Rust host."""

import json
import subprocess
import sys
import unittest
from unittest.mock import patch

from fastkernel import FastKernel


HOST = '''
import json, sys
for i, line in enumerate(sys.stdin.buffer):
    request = json.loads(line)
    if 'Load' in request:
        result = {'ok':True} if request['Load'] else {'error':'bad input'}
    elif request['Probe']['cap'] == -1:
        result = {'error':'invalid budget'}
    elif request['Probe']['cap'] == -2:
        sys.exit(3)
    else:
        result = dict(i=i, echo=request['Probe'], stats=dict(chances=1, submitted=1, resumed=1, replayed=0, seconds=.25))
    print(json.dumps(result), flush=True)
'''


class HostTests(unittest.TestCase):
    def setUp(self):
        proc = subprocess.Popen([sys.executable, '-X', 'utf8', '-B', '-c', HOST],
                                stdin=subprocess.PIPE, stdout=subprocess.PIPE, encoding='utf-8')
        with patch('engine.subprocess.Popen', return_value=proc):
            self.k = self.enterContext(FastKernel())

    def test_ordered_frames_preserve_full_requests_across_large_duplex_writes(self):
        k = self.k
        k.load({'loaded': True})
        payload = '确认\n' * 2048
        requests = [dict(buttons=[dict(step=payload, binding=i)], cap=i, cold=i%2==0,
                         focus=[dict(value=payload)], detail=False) for i in range(12)]
        replies = k.probe_many(iter(requests))
        self.assertEqual([f['echo'] for f in replies], requests)
        self.assertEqual([f['i'] for f in replies], list(range(1, 13)))
        self.assertEqual(k.probe([])['i'], 13)
        self.assertEqual(k.stats, dict(probes=13, cold=6, chances=13, submitted=13,
                                       resumed=13, replayed=0, seconds=3.25))

    def test_rejected_batch_is_drained_before_next_call(self):
        k = self.k
        self.assertEqual(k.probe_many([]), [])
        with self.assertRaises(ValueError):
            k.probe_many([dict(buttons=[])] * 2)
        k.load({'loaded': True})
        with self.assertRaisesRegex(ValueError, 'budget'):
            k.probe_many([dict(buttons=[], cap=n) for n in [1, -1, 3]])
        self.assertEqual(k.probe_many([dict(buttons=[])])[0]['i'], 4)
        self.assertEqual(k.stats['probes'], 3)
        with self.assertRaises(ValueError):
            k.load({})
        with self.assertRaises(ValueError):
            k.probe_many([dict(buttons=[])] * 2)

    def test_serialization_error_sends_nothing(self):
        k = self.k
        k.load({'loaded': True})
        with self.assertRaises(ValueError):
            k.probe_many([dict(buttons=[]), dict(buttons=[float('nan')])])
        self.assertEqual(k.probe([])['i'], 1)

    def test_unexpected_eof_invalidates_host(self):
        k = self.k
        k.load({'loaded': True})
        with self.assertRaisesRegex(RuntimeError, 'code 3'):
            k.probe_many([dict(buttons=[], cap=-2)] * 2)
        with self.assertRaises(ValueError):
            k.probe([])


if __name__ == '__main__':
    unittest.main()
