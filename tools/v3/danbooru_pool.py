"""A pool of Danbooru posts' tags for teaching the content model tags the user's library never wrote, at a small
cost: tags only (no pictures), random good posts, then only the posts that bridge (mostly known tags plus a few
new ones), capped per new tag.

    fetch   random posts of each slice (`random=true`, 200 a request, tag strings only) -> danbooru_pool.jsonl
            runs in the lora dataset downloader's venv (its client); credentials stay in its config.json
    select  the bridging posts, as corpus lines for lm.py (system or eg2 Python) -> danbooru_bridge.json

    "E:\\GEMINI workspace\\lora dataset downloader\\.venv\\Scripts\\python.exe" tools\\v3\\danbooru_pool.py fetch --requests 20
    "E:\\GEMINI workspace\\eg2-venv\\Scripts\\python.exe" tools\\v3\\danbooru_pool.py select
"""
import argparse
import collections
import json
import os
import sys

HERE = os.path.dirname(os.path.abspath(__file__))
TOOLS = os.path.dirname(HERE)
sys.path[:0] = [TOOLS, os.path.normpath(os.path.join(TOOLS, "..", "experiments", "multicast"))]
_APPDATA = os.environ.get("APPDATA") or os.path.expanduser("~")
DATA = os.path.join(_APPDATA, "com.kill9.comfyview", "preference-lab", "v3")
POOL = os.path.join(DATA, "danbooru_pool.jsonl")
# one girl alone, and a girl with a boy; score keeps to pictures people rated (a quality floor, cheap)
SLICES = {"solo": "solo score:>=20", "pair": "1boy score:>=20"}
FIELDS = "id,score,rating,tag_string_general,tag_string_character,tag_string_copyright,tag_string_meta"


def fetch(args):
    from genders import DOWNLOADER
    sys.path.insert(0, DOWNLOADER)
    import char_tags
    user, key = char_tags.load_credentials(os.path.join(DOWNLOADER, "config.json"))
    api = char_tags.DanbooruTagAPI(user, key, delay=0.5, use_cache=False)
    seen = set()
    if os.path.exists(POOL):
        for line in open(POOL, encoding="utf-8"):
            seen.add(json.loads(line)["id"])
    print(f"{len(seen)} posts already pooled ({'signed in' if user else 'anonymous'})", flush=True)
    with open(POOL, "a", encoding="utf-8") as out:
        for name, query in SLICES.items():
            for k in range(args.requests):
                try:
                    posts = api.get("posts.json", {"tags": query, "limit": 200, "random": "true", "only": FIELDS}) or []
                except Exception as e:
                    print(name, k, "failed:", type(e).__name__, flush=True)
                    continue
                new = 0
                for p in posts:
                    if p.get("id") in seen:
                        continue
                    seen.add(p["id"])
                    new += 1
                    out.write(json.dumps({"id": p["id"], "slice": name, "score": p.get("score"), "rating": p.get("rating"),
                                          "general": (p.get("tag_string_general") or "").split(),
                                          "character": (p.get("tag_string_character") or "").split(),
                                          "copyright": (p.get("tag_string_copyright") or "").split(),
                                          "meta": (p.get("tag_string_meta") or "").split()}) + "\n")
                out.flush()
                print(f"{name} request {k + 1}/{args.requests}: {len(posts)} posts, {new} new", flush=True)
    print(len(seen), "posts pooled")


# ------------------------------------------------------------------------------------------- select
VIEWS = {"comic", "multiple views", "split screen", "4koma", "2koma", "3koma", "collage", "reference sheet",
         "variations", "inset", "multiple drawings"}
CROWD = {"dual persona", "multiple persona", "multiple others", "multiple riders", "multiple girls", "2girls", "3girls", "4girls", "multiple boys", "2boys", "3boys", "1other", "2others",
         "male focus", "yaoi", "yuri", "group sex", "threesome", "mmf threesome", "ffm threesome"}
# What the user removes (2026-10-15). Tags are value-neutral otherwise: nothing else is filtered by taste.
#   minors        only tags that certainly mean a minor (the post is dropped)
#   drawing style 3d, greyscale, monochrome and the like: they change how it is drawn, not what
#   furry, futanari
#   not describing the picture: crossover, commission and other bookkeeping
#   hurting the picture: text, signatures, watermarks, censoring, insets, software names, addresses, codes, names
#                 and greetings written in the picture
#   works' names (copyright tags) are left out of the lines
MINORS = {"loli", "shota", "child", "female child", "male child", "toddler", "baby", "kindergarten uniform",
          "elementary school student"}
STYLE = {"3d", "greyscale", "monochrome", "sepia", "spot color", "partially colored", "limited palette",
         "high contrast", "realistic", "photorealistic", "photo (medium)", "sketch", "lineart", "pixel art", "oekaki",
         "chibi", "super deformed", "flat color", "cel shading", "retro artstyle", "faux traditional media",
         "anime coloring", "toon (style)", "western comics (style)", "abstract", "colorized", "inverted colors",
         "halftone", "dithering", "8-bit", "lowres"}
STYLE_WORDS = ("(medium)", "(style)", "artstyle", " parody", "greyscale", "monochrome", "crossover")
FURRY_WORDS = ("furry", "futanari", "futa ", "newhalf", "anthro", "body fur", "snout")
BOOKKEEPING = {"you're doing it wrong", "crossover", "parody", "meme", "spoilers", "cosplay photo", "official art", "game cg", "promotional art",
               "key visual", "album cover", "cover", "cover page", "magazine cover", "novel illustration",
               "collaboration", "artist collaboration", "trait connection", "highres",
               "absurdres", "incredibly absurdres", "commentary", "commentary request", "translated",
               "translation request", "check translation", "partially translated", "bad id", "bad pixiv id",
               "bad twitter id", "md5 mismatch", "duplicate", "third-party edit", "edited", "revision", "tagme",
               "derivative work", "paid reward available", "dated"}   # `url`, `dated` as words only: curly hair
BOOKKEEPING_WORDS = ("commission", "request", "reward", "available at", "mismatch", "edit ", "translat")
HARM_WORDS = ("artist name", "signature", "watermark", "text", "censor", "inset", "software", "program", "procreate",
              "web address", "qr code", "logo", "patreon", "username", "copyright", "fanbox",
              "pixiv id", "twitter", "subtitled", "character name", "copyright name", "happy birthday")
KNOWN = 0.85          # share of a post's usable tags the model already knows
MIN_DANBOORU = 1000   # a new tag Danbooru uses at least this often (the picture model likely knows it)
PER_TAG = 60          # bridging posts kept per new tag
MIN_CONTEXTS = 15     # minimum bridging posts a new tag must have in the pool to be taught


def select(args):
    """Bridging posts as pretraining lines: the post is one of the generator's casts (one girl, or a girl and a boy;
    no split views, no minors, no furry/futanari), its tags lose what the user removes (drawing style, bookkeeping,
    words that hurt the picture, drawing-error words), most of the rest are known, and it teaches at least one new
    tag that has at least --min-contexts bridging posts in the pool (at most --per-tag posts a new tag)."""
    import csv
    from tag_policy import is_anomaly, is_defect, is_disliked
    data = json.load(open(os.path.join(DATA, args.model, "corpus.json"), encoding="utf-8"))
    lib_counts = collections.Counter(t for L in data["corpus"] if not L.get("extra") for t in set(L["tags"]))
    vocab = {t for t, c in lib_counts.items() if c >= 2} if lib_counts else set(data["vocab"])
    count = {}
    _csv_path = os.path.join(
        os.environ.get("APPDATA") or os.path.expanduser("~"),
        "com.kill9.comfyview",
        "tags",
        "danbooru.csv",
    )
    if os.path.isfile(_csv_path):
        with open(_csv_path, encoding="utf-8", errors="replace") as _f:
            for r in csv.reader(_f):
                if len(r) > 2 and r[2].strip().isdigit():
                    count[r[0].strip().replace("_", " ")] = int(r[2])
    from genders import danbooru_dict
    kind, _ = danbooru_dict()

    def usable(t):
        return not (is_defect(t) or kind.get(t) == 3 or t in STYLE or t in BOOKKEEPING or any(w in t for w in STYLE_WORDS)
                    or any(w in t for w in FURRY_WORDS) or any(w in t for w in BOOKKEEPING_WORDS)
                    or any(w in t for w in HARM_WORDS) or is_disliked(t))     # the user's dislikes: tag_policy
    per_tag = getattr(args, "per_tag", PER_TAG)
    min_ctx = getattr(args, "min_contexts", MIN_CONTEXTS)
    known_floor = getattr(args, "known", KNOWN)
    dropped = collections.Counter()
    posts = [json.loads(l) for l in open(POOL, encoding="utf-8")]
    posts.sort(key=lambda p: -(p.get("score") or 0))     # better-rated posts first
    candidates, avail = [], collections.Counter()
    for p in posts:
        G = [t.replace("_", " ") for t in p["general"]]
        S = set(G)
        # one girl alone, or a girl and a boy (the generator's two casts); split views are a drawing failure
        # a body drawn with extra parts: the whole picture goes, not only the word (user, 2026-10-16)
        if ("1girl" not in S or S & VIEWS or S & CROWD or S & MINORS or any(w in t for t in S for w in FURRY_WORDS)
                or any(is_anomaly(t) for t in S)):
            dropped["outside the domain"] += 1
            continue
        cast = "pair" if "1boy" in S else "solo"
        if cast == "solo" and "solo" not in S:
            dropped["outside the domain"] += 1
            continue
        tags = [t for t in G if usable(t)]
        body = [t for t in tags if t not in ("1girl", "1boy", "solo", "hetero")]
        if not body:
            continue
        known = sum(t in vocab for t in body) / len(body)
        new = [t for t in body if t not in vocab and count.get(t, 0) >= MIN_DANBOORU]
        if known < known_floor or not new:
            dropped["not bridging"] += 1
            continue
        candidates.append((cast, p["character"], body, new))
        avail.update(set(new))
    viable = {t for t, c in avail.items() if c >= min_ctx}
    lines, contexts = [], collections.Counter()
    for cast, chars, body, new in candidates:
        vnew = [t for t in new if t in viable and contexts[t] < per_tag]
        if not vnew:
            dropped["below min_contexts or capped"] += 1
            continue
        taught = [t for t in new if t in viable]
        contexts.update(taught)
        # the character's name stays (her block); the work's name does not (user, 2026-10-15)
        # strip non-viable new tags so sub-threshold noise tags never pollute the model's vocabulary
        names = [t.replace("_", " ") for t in chars]
        lead = ["1girl", "1boy", "hetero"] if cast == "pair" else ["1girl", "solo"]
        kept_body = [t for t in body if t not in lead and (t in vocab or t in viable)]
        lines.append({"cast": cast, "tags": lead + names[:1] + kept_body})
    out = getattr(args, "out", None) or os.path.join(DATA, "danbooru_bridge.json")
    if not os.path.isabs(out):
        out = os.path.join(DATA, out)
    json.dump({"lines": lines, "new_tags": dict(contexts.most_common()),
               "config": {"per_tag": per_tag, "min_contexts": min_ctx, "known": known_floor}},
              open(out, "w", encoding="utf-8"), ensure_ascii=False)
    print(f"{len(posts)} posts: {len(lines)} bridging lines kept, {dict(dropped)}; {len(contexts)} new tags taught "
          f"(min {min(contexts.values(), default=0)}, {sum(c >= 20 for c in contexts.values())} with 20+ contexts)")
    print("most taught:", ", ".join(f"{t} {c}" for t, c in contexts.most_common(25)))
    print("->", out)


if __name__ == "__main__":
    sys.stdout.reconfigure(encoding="utf-8")
    ap = argparse.ArgumentParser()
    ap.add_argument("cmd", choices=["fetch", "select"])
    ap.add_argument("--requests", default="20", help="fetch: requests per slice; select: the library export")
    ap.add_argument("--model", default="lm", help="select: the model folder whose vocabulary counts as known")
    ap.add_argument("--per-tag", type=int, default=PER_TAG, help="select: max bridging posts kept per new tag")
    ap.add_argument("--min-contexts", type=int, default=MIN_CONTEXTS,
                    help="select: min bridging posts a new tag needs in the pool to be taught")
    ap.add_argument("--known", type=float, default=0.80, help="select: min share of known tags in a bridging post")
    ap.add_argument("--out", default=None, help="select: output file name or path (default: danbooru_bridge.json)")
    a = ap.parse_args()
    if a.cmd == "fetch":
        a.requests = int(a.requests)
    {"fetch": fetch, "select": select}[a.cmd](a)
