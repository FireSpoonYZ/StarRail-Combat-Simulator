"""Make the original axis scripts importable without a working-directory assumption."""

from pathlib import Path
import sys


AXIS = Path(__file__).resolve().parents[1] / "axis"
if str(AXIS) not in sys.path:
    sys.path.insert(1, str(AXIS))
