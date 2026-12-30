"""One read-only 4.8.0 data loader and a strict Rust Session frontier per BattleInput."""

import json
import os
from pathlib import Path
import subprocess


_ROOT = Path(__file__).resolve().parents[2]
_EXE = _ROOT / 'target/release/examples' / ('axis_search.exe' if os.name == 'nt' else 'axis_search')


class Kernel:
    """Use as a context manager. Each load drops all previously cached worlds."""

    def __init__(self, exe=None, data=None):
        self._proc = subprocess.Popen(
            [exe or _EXE, data or _ROOT / 'target/tbg-480'],
            stdin=subprocess.PIPE, stdout=subprocess.PIPE, encoding='utf-8',
        )
        self._loaded = False

    def __enter__(self):
        return self

    def __exit__(self, *exc):
        self._proc.__exit__(*exc)

    def _request(self, request: dict) -> dict:
        line = json.dumps(request, allow_nan=False, ensure_ascii=False, separators=(',', ':'))
        try:
            self._proc.stdin.write(line + '\n')
            self._proc.stdin.flush()
            reply = self._proc.stdout.readline()
        except BrokenPipeError as e:
            raise RuntimeError('axis_search pipe closed') from e
        if not reply:
            raise RuntimeError(f'axis_search exited with code {self._proc.wait()}')
        result = json.loads(reply)
        if 'error' in result:
            raise ValueError(result['error'])
        return result

    def load(self, config: dict) -> None:
        self._loaded = False
        self._request({'Load': config})
        self._loaded = True

    def probe(self, buttons: list, *, cap=128, focus=(), detail=True, cold=False) -> dict:
        """Bound new splits, not deterministic steps. A cold probe never reads or writes the cache."""
        if not self._loaded:
            raise ValueError('load a BattleInput before probing')
        return self._request({'Probe': {
            'buttons': buttons, 'cap': cap, 'focus': focus, 'detail': detail, 'cold': cold,
        }})
