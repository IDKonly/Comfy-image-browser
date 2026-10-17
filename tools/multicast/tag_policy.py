"""What a tag does to the picture, decided once for the whole pipeline (user, 2026-10-12: solve it at the
pipeline, not by banning tags in one generator).

A prompt's tags pass five layers: the library lines they are learnt from, the generator that draws them,
the recombiner's rules and dislike filter, the loop's adopted rules, and finalize (the body's rules). A
tag's kind says at which layer it is dealt with, the same way everywhere:

- DEFECT: Danbooru's words for a drawing error (`bad anatomy`, `artistic error`, `extra digits` ...). Asked
  for, they draw the error (loop renders with one failed 31.8% against 13.1%, n 22). They are stripped from
  the library lines as they are read (multicast.library, autoloop_real.library_lines), so nothing learns or
  draws them, and from every finished prompt (finalize.finalize) whatever made it.
- In-picture text and sound (`speech bubble`, `sound effects`, `spoken heart`, `moaning`): part of the
  scene, like a moan drawn in the picture. Kept (the user, 2026-10-12); `speech bubble` left the loop's
  dislike words.
- The user's dislike words (autoloop_real.DISLIKE_WORDS: watermark, signature, artist name ...): the
  recombiner's filter, as the app has it.
- DISLIKED: what the user just does not want (2026-10-15): any pubic hair, any facial hair (beard, mustache,
  goatee, stubble). The v3 generator never writes them (its own choice and the template's character tags) and
  Danbooru lines drop them; a prompt the user asks for one in (Include) keeps it.
- A content tag that only sounds alarming (`bad end`, a story's ending; `deformed anus`, a fetish) is not a
  defect.
"""
import re

DEFECT = re.compile(r"^(bad (anatomy|hands?|feet|foot|proportions|arms?|legs?|vulva|penis|anus|perspective|face|eyes|"
                    r"mouth|reflection|shadow|neck|body|fingers?)|anatomical nonsense|artistic error|wrong hand|"
                    r"wrong (foot|feet)|extra (digits|fingers|toes)|fewer digits|missing (fingers?|toes?)|"
                    r"poorly drawn( .*)?|jpeg artifacts|lowres|worst quality|low quality)$")
# a body with parts it should not have (user, 2026-10-16: `extra arms` and the like out of the tag lists;
# `extra ears` stays: animal and human ears together is a character design the library writes 425 times)
ANOMALY = re.compile(r"^(extra (arms?|legs?|faces?|mouths?|eyes|heads?|hands|breasts|nipples|penises|pussies)|"
                     r"multiple (heads|legs|arms|faces|mouths)|deformed|disembodied head)$")


def is_defect(tag):
    t = tag.strip().lower()
    return bool(DEFECT.match(t) or ANOMALY.match(t))


def is_anomaly(tag):
    return bool(ANOMALY.match(tag.strip().lower()))


def clean(tags):
    """The tags without the drawing-error words, order kept."""
    return [t for t in tags if not is_defect(t)]


DISLIKED = re.compile(r"pubic hair|facial hair|\bbeard|\bmus?tache|moustache|\bgoatee|\bstubble")


def is_disliked(tag):
    return bool(DISLIKED.search(tag.strip().lower()))
