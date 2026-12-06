"""Prompt -> clean danbooru-style tag list.

The prompts in the index are A1111/ComfyUI generation prompts, not booru captions:
they carry weight syntax, LoRA tokens, escaped parens around character names, and
copy-pasted quality boilerplate. This module reduces one to the tags that actually
describe the picture, which is the only part TIPO is trained to predict.
"""
import re

# Emphasis/weight syntax is a generator instruction, never part of a tag. Escaped
# parens are, though -- `\(chainsaw man\)` is half of a character tag.
_ESC_OPEN, _ESC_CLOSE = "\x00", "\x01"
_WEIGHT = re.compile(r":\s*-?\d+(?:\.\d+)?\s*$")
_SYNTAX = re.compile(r"<[^>]*>")


def _split_top_level(prompt: str) -> list:
    """Split on commas that are not inside a (…) or […] group."""
    out, buf, depth = [], [], 0
    for ch in prompt:
        if ch in "([{":
            depth += 1
        elif ch in ")]}":
            depth = max(0, depth - 1)
        if ch == "," and depth == 0:
            out.append("".join(buf))
            buf = []
        else:
            buf.append(ch)
    out.append("".join(buf))
    return out


def split_tags(prompt: str):
    """Yield (tag, was_weighted) pairs. `was_weighted` marks tags that arrived
    wrapped in emphasis syntax -- the strongest available signal that the author
    meant them as a steering instruction rather than a description."""
    p = prompt.replace(r"\(", _ESC_OPEN).replace(r"\)", _ESC_CLOSE)
    p = _SYNTAX.sub(",", p)  # LoRA / embedding tokens, dropped outright
    for chunk in _split_top_level(p):
        raw = chunk.strip()
        if not raw:
            continue
        weighted = False
        # Peel emphasis layers: (tag), ((tag)), (tag:1.4), [tag]
        while raw and raw[0] in "([{" and raw[-1] in ")]}":
            weighted = True
            raw = raw[1:-1].strip()
            raw = _WEIGHT.sub("", raw).strip()
        # A group may itself hold several tags: (a, b:1.2)
        inner = _split_top_level(raw) if "," in raw else [raw]
        for piece in inner:
            tag = _WEIGHT.sub("", piece.strip()).strip()
            # Danbooru -- and so TIPO -- writes `chappii (paon gunsou)` plainly; the
            # backslashes are an A1111 escaping convention that must not reach training.
            tag = tag.replace(_ESC_OPEN, "(").replace(_ESC_CLOSE, ")")
            tag = tag.replace("_", " ").lower()
            tag = re.sub(r"\s+", " ", tag).strip(" ,")
            if tag:
                yield tag, weighted


def tags_of(prompt: str) -> list:
    seen, out = set(), []
    for tag, _ in split_tags(prompt):
        if tag not in seen:
            seen.add(tag)
            out.append(tag)
    return out
