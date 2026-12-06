"""v3 package initialization: ensure tools/ and isolated experiments/ paths are on sys.path."""
import os
import sys

_TOOLS = os.path.dirname(os.path.dirname(os.path.abspath(__file__)))
_REPO = os.path.dirname(_TOOLS)
_EXP = os.path.join(_REPO, "experiments")
for _p in (
    _TOOLS,
    os.path.join(_EXP, "multicast"),
    os.path.join(_EXP, "autoloop"),
    os.path.join(_EXP, "py"),
):
    if os.path.isdir(_p) and _p not in sys.path:
        sys.path.append(_p)
