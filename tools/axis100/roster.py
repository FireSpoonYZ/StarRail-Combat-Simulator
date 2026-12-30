"""Read exactly one hash-pinned Axis100 split; never enumerate other inputs."""

from hashlib import sha256
import json
from pathlib import Path


_ROOT = Path(__file__).resolve().parents[2]
_DATA = _ROOT / 'examples/axis100'
_LOCKS = {
    'train': 'd5c8e34c396485180f342ef726fb72f91a688899cda9a80a386fee67d93b919c',
    'dev': '8a0570cc576b121a57929bbb753331338d12c7a76a0d9509500679edec2efd54',
}
BLIND_SHA256 = '1ef6f8352ce137eed6ca682ec13f4b302f973c0822b1678244de0d3305918109'
C1_SHA256 = '5bb79c7a630d3011d1f19b15af2011d5d74a8caf472ca5d73f5bb4da02bb9f23'


def _read(path: Path, expected: str):
    raw = path.read_bytes()
    if sha256(raw).hexdigest() != expected:
        raise ValueError(f'roster SHA256 mismatch: {path}')
    return json.loads(raw)


def _load(manifest: Path, expected: str, split: str) -> list[dict]:
    rows = _read(manifest, expected)
    for row in rows:
        if row['split'] != split:
            raise ValueError(f'wrong split in {manifest}')
        row['config'] = _read(_ROOT / row['path'], row['sha256'])
    return rows


def load_split(split: str) -> list[dict]:
    """Return the 511 admitted train tasks or the 24 dev tasks, not unsupported.json."""
    if split not in _LOCKS:
        raise ValueError('expected train or dev')
    return _load(_DATA / f'{split}.json', _LOCKS[split], split)


def load_course(course: str) -> list[dict]:
    """Explicit training-only ladder; this does not change the original train split."""
    if course != 'c1':
        raise ValueError('expected c1')
    return _load(_DATA / 'c1.json', C1_SHA256, 'train')


def load_blind(manifest: Path, sha256: str) -> list[dict]:
    """For the locked evaluation only. Includes the unsupported row in the denominator."""
    if sha256 != BLIND_SHA256:
        raise ValueError('not the precommitted blind roster')
    return _load(Path(manifest), sha256, 'blind')
