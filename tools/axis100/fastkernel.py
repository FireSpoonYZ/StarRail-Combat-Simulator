"""Ordered batches for one unmodified, resident axis_search JSON-lines host."""

from concurrent.futures import ThreadPoolExecutor
import json

import bridge
from engine import Kernel


def _probe(buttons, *, cap=128, focus=(), detail=True, cold=False):
    return dict(buttons=buttons, cap=cap, focus=focus, detail=detail, cold=cold)


class FastKernel(Kernel):
    """Single caller. A batch is ordered, not atomic: even a rejected line gets a reply."""

    def __init__(self, exe=None, data=None):
        super().__init__(exe, data)
        self.stats = dict(probes=0, cold=0, chances=0, submitted=0, resumed=0, replayed=0, seconds=0.)
        self._writer = ThreadPoolExecutor(max_workers=1)

    def __exit__(self, *exc):
        self._writer.shutdown()
        super().__exit__(*exc)

    def _count(self, frame, cold):
        self.stats['probes'] += 1
        self.stats['cold'] += int(cold)
        for key in ('chances', 'submitted', 'resumed', 'replayed', 'seconds'):
            self.stats[key] += frame['stats'][key]
        return frame

    def probe(self, buttons, *, cap=128, focus=(), detail=True, cold=False):
        return self._count(super().probe(buttons, cap=cap, focus=focus, detail=detail, cold=cold), cold)

    def probe_many(self, requests):
        """Like [probe(**r) for r in requests], overlapping pipe I/O, never reordering probes."""
        batch = [_probe(**r) for r in requests]
        if len(batch) < 2:
            return [self.probe(**r) for r in batch]
        if not self._loaded:
            raise ValueError('load a BattleInput before probing')
        lines = ''.join(json.dumps({'Probe': r}, allow_nan=False, ensure_ascii=False,
                                   separators=(',', ':')) + '\n' for r in batch).encode('utf-8')

        def send():
            try:
                self._proc.stdin.buffer.write(lines)
                self._proc.stdin.buffer.flush()
            except BaseException:
                self._proc.kill()  # Unblock the reader if not all requests reached the host.
                raise

        # Either Windows pipe can fill before the other end has finished writing.
        pending = self._writer.submit(send)
        try:
            replies = []
            for _ in batch:
                line = self._proc.stdout.readline()
                if not line:
                    raise RuntimeError(f'axis_search exited with code {self._proc.wait()}')
                replies.append(json.loads(line))
            pending.result()
        except BaseException:
            self._loaded = False
            self._proc.kill()
            raise
        for reply, req in zip(replies, batch):
            if 'error' not in reply:
                self._count(reply, req['cold'])
        for reply in replies:
            if 'error' in reply:
                raise ValueError(reply['error'])
        return replies
