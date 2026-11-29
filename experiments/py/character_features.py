"""Which hair ornaments and eyewear belong to which character — the table the recombiner reads.

The recombiner keeps a scene's hairclip with the scene and a character's glasses with the
character only if it knows which is which (see `wildcard/recombine/bindings.rs`). This builds that
table, `character_features.json`, beside the tag dictionary.

User's rule (2026-10-04): a hair ornament is a character feature only for a character it is bound
to; a character that cannot be judged binds nothing and the ornament stays an ornament. Judge from
the tag screening folder alone; where it has too few pictures of a character, Danbooru may say.

    python character_features.py build
        Every character the tag screening folder has at least --min-pictures pictures of: the
        hair ornaments and eyewear (lexicon: accessory on the hair or the eyes, not an occluder)
        in at least --share of them are bound. A named character is a danbooru character tag
        (category 4); an original one is the set of hair and eye tags that define her.
        Merges what `danbooru` found for the characters the folder could not judge.

    <lora dataset downloader>/.venv/Scripts/python.exe character_features.py danbooru
        For each named character the folder could not judge that the library uses in at least
        --min-lines one-girl prompts: a sample of her solo posts names the candidate accessories,
        the global post counts measure them (the downloader's `char_tags.py` method, its client and
        its cache), and one in at least --share of her posts is bound. Then merges, as `build` does.
"""
import argparse
import collections
import csv
import datetime
import hashlib
import json
import os
import re
import subprocess
import sys
import tempfile
from pathlib import Path

HERE = os.path.dirname(os.path.abspath(__file__))
DATA = os.path.join(os.environ.get("APPDATA", ""), "com.kill9.comfyview")
LIB = os.path.join(DATA, "preference-lab", "solo", "requests.jsonl")
DICT = os.path.join(DATA, "tags", "danbooru.csv")
OUT = os.path.join(DATA, "tags", "character_features.json")
FOUND = os.path.join(DATA, "tags", "character_features_danbooru.jsonl")
CACHE = os.path.join(DATA, "tags", "danbooru_cache")
SCREENING = r"E:\ComfyUI_windows_portable_nvidia\ComfyUI\output\tag screening"
LAB = os.path.join(HERE, "..", "preference-lab", "target", "release", "preference-lab.exe")
DOWNLOADER = r"E:\GEMINI workspace\lora dataset downloader"


def lexicon(lab, tags):
    with tempfile.TemporaryDirectory() as tmp:
        src, dst = os.path.join(tmp, "tags.txt"), os.path.join(tmp, "lex.jsonl")
        open(src, "w", encoding="utf-8").write("\n".join(sorted(tags)))
        subprocess.run([lab, "--lexicon", src, dst], check=True, stdout=subprocess.DEVNULL)
        return {o["tag"]: o for o in map(json.loads, open(dst, encoding="utf-8"))}


def is_accessory(entry):
    """A hair ornament or eyewear: what a character may wear as part of who she is."""
    return entry and entry["component"] == "accessory" and entry["region"] in ("hair", "eyes") \
        and entry["role"] != "occluder"


def categories():
    out = {}
    with open(DICT, encoding="utf-8") as f:
        for row in csv.reader(f):
            if len(row) >= 2:
                out[row[0].replace("_", " ")] = row[1]
    return out


def base_name(name):
    """`toki (bunny) (blue archive)` and `toki (blue archive)` are one girl."""
    return name.split(" (")[0]


def folder_rows():
    present = set()
    for root, _, files in os.walk(SCREENING):
        for f in files:
            if f.lower().endswith(".png"):
                present.add(os.path.join(root, f).replace("\\", "/").lower())
    rows = []
    for line in open(LIB, encoding="utf-8"):
        o = json.loads(line)
        p = o["file"].replace("\\", "/")
        if "/tag screening/" in p and p.lower() in present:
            rows.append(o)
    return rows, len(present)


def corpus_counts(cat):
    """One-girl prompt lines per named character in the whole library — what the recombiner meets."""
    seen, counts = set(), collections.Counter()
    for line in open(LIB, encoding="utf-8"):
        o = json.loads(line)
        if "/auto screening/" in o["file"].replace("\\", "/") or "1girl" not in o["tags"]:
            continue
        key = ", ".join(o["tags"])
        if key in seen:
            continue
        seen.add(key)
        for t in o["written"]:
            if cat.get(t) == "4":
                counts[t] += 1
    return counts


def judge(groups, accessories, n_min, share):
    out = {}
    for key, rows in groups.items():
        n = len(rows)
        if n < n_min:
            continue
        c = collections.Counter(t for tags in rows for t in set(tags) if t in accessories)
        shares = {t: round(k / n, 3) for t, k in c.most_common() if k / n >= 0.2}
        out[key] = {"pictures": n, "bound": sorted(t for t, s in shares.items() if s >= share), "shares": shares}
    return out


def build(args, quiet=False):
    rows, pictures = folder_rows()
    cat = categories()
    lex = lexicon(args.lab, {t for o in rows for t in o["written"]})
    accessories = {t for t, e in lex.items() if is_accessory(e)}

    named, original = collections.defaultdict(list), collections.defaultdict(list)
    for o in rows:
        tags = o["written"]
        names = sorted({t for t in tags if cat.get(t) == "4"})
        if names:
            if len({base_name(n) for n in names}) == 1 and "1girl" in tags:
                for n in names:
                    named[n].append(tags)
            continue
        core = tuple(sorted(t for t in tags if lex.get(t, {}).get("component") == "character"
                            and lex.get(t, {}).get("region") in ("hair", "eyes")))
        if len(core) >= 3:
            original[core].append(tags)

    entries = []
    for name, j in sorted(judge(named, accessories, args.min_pictures, args.share).items()):
        entries.append({"name": name, "kind": "named", "match": [name], "source": "tag screening", **j})
    for core, j in sorted(judge(original, accessories, args.min_pictures, args.share).items(), key=lambda kv: -kv[1]["pictures"]):
        entries.append({"name": ", ".join(core), "kind": "original", "match": list(core), "source": "tag screening", **j})

    judged = {e["name"] for e in entries if e["kind"] == "named"}
    corpus = corpus_counts(cat)
    undetermined = [{"name": n, "corpus_lines": k, "folder_pictures": len(named.get(n, []))}
                    for n, k in corpus.most_common() if n not in judged]

    # what Danbooru said about the characters the folder could not judge
    found = {}
    if os.path.exists(FOUND):
        for line in open(FOUND, encoding="utf-8"):
            try:
                r = json.loads(line)
            except ValueError:
                continue
            found[r["name"]] = r
    for u in undetermined:
        r = found.get(u["name"])
        if r and not r.get("error"):
            entries.append({"name": u["name"], "kind": "named", "match": [u["name"]], "source": "danbooru",
                            "posts": r["posts"], "bound": r["bound"], "shares": r["shares"]})

    table = {"built": datetime.datetime.now().isoformat(timespec="seconds"),
             "rule": "an accessory on the hair or the eyes is bound to a character when it is in at least "
                     f"{args.share:.0%} of her tag screening pictures (at least {args.min_pictures} of them), "
                     "or, for a named character the folder has too few of, in half of her Danbooru posts",
             "folder": SCREENING, "folder_pictures": pictures, "pictures_with_prompts": len(rows),
             "characters": entries, "undetermined": [u for u in undetermined if u["name"] not in found]}
    os.makedirs(os.path.dirname(args.out), exist_ok=True)
    with open(args.out, "w", encoding="utf-8") as f:
        json.dump(table, f, ensure_ascii=False, indent=1)
    if not quiet:
        bound = [e for e in entries if e["bound"]]
        print(f"tag screening: {pictures} pictures, {len(rows)} with a prompt")
        print(f"judged: {sum(e['source'] == 'tag screening' for e in entries)} characters from the folder "
              f"({sum(e['kind'] == 'original' for e in entries)} original), "
              f"{sum(e['source'] == 'danbooru' for e in entries)} from Danbooru; {len(bound)} bind something")
        for e in bound[:40]:
            print(f"   {e['name'][:60]:60s} {e.get('pictures', e.get('posts')):6d}  {', '.join(e['bound'])}")
        print(f"undetermined: {len(table['undetermined'])} named characters; wrote {args.out}")


# --------------------------------------------------------------------------------------- Danbooru

def danbooru(args):
    sys.path.insert(0, DOWNLOADER)
    import char_tags  # the downloader's client: DNS-over-HTTPS, retries, rate limits, disk cache

    class Client(char_tags.DanbooruTagAPI):
        """Reads the downloader's cache first, so nothing it already fetched is asked again."""

        def get(self, endpoint, params):
            key = json.dumps([endpoint, params], sort_keys=True, ensure_ascii=False)
            theirs = Path(DOWNLOADER) / "chartags_cache" / (hashlib.sha1(key.encode("utf-8")).hexdigest() + ".json")
            if self.use_cache and theirs.exists():
                self.cache_hits += 1
                return json.loads(theirs.read_text(encoding="utf-8"))
            return super().get(endpoint, params)

    if not os.path.exists(args.out):
        raise SystemExit("run `build` first: it lists the characters the folder cannot judge")
    table = json.load(open(args.out, encoding="utf-8"))
    done = set()
    if os.path.exists(FOUND):
        done = {json.loads(l)["name"] for l in open(FOUND, encoding="utf-8") if l.strip()}
    todo = [u["name"] for u in table["undetermined"] if u["corpus_lines"] >= args.min_lines and u["name"] not in done]
    if args.limit:
        todo = todo[: args.limit]
    user, key = char_tags.load_credentials(os.path.join(DOWNLOADER, "config.json"))
    api = Client(user, key, delay=args.delay, cache_dir=CACHE)
    print(f"{len(todo)} characters to ask Danbooru about ({'signed in' if user else 'anonymous'})", flush=True)
    with open(FOUND, "a", encoding="utf-8") as log:
        for i, name in enumerate(todo, 1):
            try:
                result = ask(api, char_tags, name, args)
            except Exception as e:  # a character that fails is recorded and skipped, never retried in a loop
                result = {"name": name, "error": f"{type(e).__name__}: {e}"}
            log.write(json.dumps(result, ensure_ascii=False) + "\n")
            log.flush()
            if i % 10 == 0 or i == len(todo):
                print(f"   {i}/{len(todo)}  calls {api.calls}, cache hits {api.cache_hits}", flush=True)
    build(args)


def ask(api, char_tags, name, args):
    tag = name.replace(" ", "_")
    total = api.count_posts(tag)
    if not total:
        tag, total = char_tags.resolve_character_tag(api, name)
        if not tag:
            return {"name": name, "error": "no such character tag"}
    posts = api.search_posts(f"{tag} solo", limit=200)
    # tag strings split on spaces; the names come back from the underscored form
    sample = [{t.replace("_", " ") for t in (p.get("tag_string_general") or "").split()} for p in posts]
    if not sample:
        return {"name": name, "tag": tag, "posts": total, "error": "no solo posts"}
    tally = collections.Counter(t for s in sample for t in s)
    lex = lexicon(args.lab, set(tally))
    cands = [t for t, k in tally.most_common() if is_accessory(lex.get(t)) and k / len(sample) >= args.floor][: args.verify]
    shares = {}
    for t in cands:
        shares[t] = round(api.count_posts(f"{tag} {t.replace(' ', '_')}") / total, 3)
    return {"name": name, "tag": tag, "posts": total, "sample": len(sample),
            "bound": sorted(t for t, s in shares.items() if s >= args.danbooru_share), "shares": shares}


def main():
    ap = argparse.ArgumentParser()
    sub = ap.add_subparsers(dest="cmd", required=True)
    for name in ("build", "danbooru"):
        p = sub.add_parser(name)
        p.add_argument("--out", default=OUT)
        p.add_argument("--lab", default=LAB)
        p.add_argument("--min-pictures", type=int, default=20, help="tag screening pictures before a character is judged")
        p.add_argument("--share", type=float, default=0.8, help="share of her pictures a bound accessory is in")
        if name == "danbooru":
            p.add_argument("--min-lines", type=int, default=5, help="library prompts a character needs to be asked about")
            p.add_argument("--danbooru-share", type=float, default=0.5, help="share of her posts a bound accessory is in")
            p.add_argument("--floor", type=float, default=0.25, help="sample share before a candidate is counted")
            p.add_argument("--verify", type=int, default=6, help="candidates counted per character")
            p.add_argument("--delay", type=float, default=0.4)
            p.add_argument("--limit", type=int, default=0)
    args = ap.parse_args()
    sys.stdout.reconfigure(encoding="utf-8")
    {"build": build, "danbooru": danbooru}[args.cmd](args)


if __name__ == "__main__":
    main()
