"""kgen's own tag vocabulary -- the same lists TIPO was trained against."""
import os, kgen
from kgen.metainfo import SPECIAL, POSSIBLE_QUALITY_TAGS

_DIR = os.path.join(os.path.dirname(kgen.__file__), "tag-list")


def _load(name):
    with open(os.path.join(_DIR, name), encoding="utf-8") as fh:
        return {line.strip().lower() for line in fh if line.strip()}


ARTIST = _load("artist.txt")
CHARACTER = _load("characters.txt")
COPYRIGHT = _load("copyrights.txt")
META = _load("meta.txt")
SPECIAL = {t.lower() for t in SPECIAL}
QUALITY = {t.lower() for t in POSSIBLE_QUALITY_TAGS} | {
    # Seen in this corpus but absent from kgen's list.
    "amazing quality", "score 9", "score 8", "score 7", "score 6", "score 5", "score 4",
}
# Render instructions rather than descriptions: they steer the sampler, they are not
# things visible in the picture, and none of them is a danbooru tag.
DIRECTIVE = {
    "ambient occlusion", "no lineart", "deformed", "8k uhd", "hyper-detailed",
    "hyper detailed", "ultra-detailed", "ultra detailed", "highly detailed",
    "photorealistic", "realistic", "raw photo", "high resolution", "detailed",
}
DROP = QUALITY | META | DIRECTIVE


def category(tag):
    """kgen's own precedence: count tags first, then the curated name lists."""
    if tag in SPECIAL:
        return "special"
    if tag in CHARACTER:
        return "characters"
    if tag in COPYRIGHT:
        return "copyrights"
    if tag in ARTIST:
        return "artist"
    return "general"
