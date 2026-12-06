"""Danbooru's picture of each named character in the library: the general tags of up to 200 of its solo posts,
counted (-> characters_danbooru.json beside the store, read by characters.py). Resumable: characters already
counted are skipped, and the file is saved every 25.

Runs in the lora dataset downloader's venv (its Danbooru client, curl_cffi); the credentials stay in its
config.json and are never printed:

    "E:\\GEMINI workspace\\lora dataset downloader\\.venv\\Scripts\\python.exe" tools\\v3\\char_fetch.py [--min-lines 2]
"""
import argparse
import collections
import json
import os
import sys
import time

HERE = os.path.dirname(os.path.abspath(__file__))
TOOLS = os.path.dirname(HERE)
sys.path[:0] = [os.path.normpath(os.path.join(TOOLS, "..", "experiments", "multicast"))]
from genders import DOWNLOADER, dan_name, danbooru_dict  # noqa: E402

_APPDATA = os.environ.get("APPDATA") or os.path.expanduser("~")
DATA = os.path.join(_APPDATA, "com.kill9.comfyview", "preference-lab", "v3")
OUT = os.path.join(DATA, "characters_danbooru.json")
REQUESTS = os.path.join(_APPDATA, "com.kill9.comfyview", "preference-lab", "solo", "requests.jsonl")
PREMADE = r"E:\ComfyUI_windows_portable_nvidia\ComfyUI\custom_nodes\comfyui-impact-pack\wildcards\premadeCharicter.txt"


def library_characters():
    """{character: lines} over the library's distinct prompts (no numpy: this venv has none)."""
    cat, _ = danbooru_dict()
    seen, n = set(), collections.Counter()
    for line in open(REQUESTS, encoding="utf-8"):
        o = json.loads(line)
        if "/auto screening/" in o["file"].replace("\\", "/"):
            continue
        T = tuple(t.strip() for t in o["tags"].split(",") if t.strip()) if isinstance(o["tags"], str) else tuple(o["tags"])
        if T in seen:
            continue
        seen.add(T)
        for c in {dan_name(t) for t in T} - {None}:
            if cat.get(c) == 4:
                n[c] += 1
    for line in open(PREMADE, encoding="utf-8"):
        for t in line.split(","):
            c = dan_name(t.strip())
            if c and cat.get(c) == 4:
                n[c] += 1000          # the user's own characters always
    return n


def save(known):
    """Atomic, and patient: a reader holding the file open (characters.py build) blocks the replace on Windows."""
    tmp = OUT + ".tmp"
    with open(tmp, "w", encoding="utf-8") as f:
        json.dump(known, f, ensure_ascii=False)
    for attempt in range(30):
        try:
            os.replace(tmp, OUT)
            return
        except PermissionError:
            time.sleep(2)
    raise


def main():
    ap = argparse.ArgumentParser()
    ap.add_argument("--min-lines", type=int, default=2)
    a = ap.parse_args()
    sys.path.insert(0, DOWNLOADER)
    import char_tags
    os.makedirs(DATA, exist_ok=True)
    known = json.load(open(OUT, encoding="utf-8")) if os.path.exists(OUT) else {}
    n = library_characters()
    todo = [c for c, k in n.most_common() if k >= a.min_lines and c not in known]
    user, key = char_tags.load_credentials(os.path.join(DOWNLOADER, "config.json"))
    api = char_tags.DanbooruTagAPI(user, key, delay=0.4, use_cache=False)
    print(f"{len(todo)} characters to ask ({'signed in' if user else 'anonymous'}), {len(known)} known", flush=True)
    for i, c in enumerate(todo, 1):
        tag = c.replace(" ", "_")
        try:
            posts = api.get("posts.json", {"tags": f"{tag} solo", "limit": 200,
                                           "only": "tag_string_general,tag_string_character,tag_string_copyright"}) or []
            general, copyright, kept = collections.Counter(), collections.Counter(), 0
            for p in posts:
                if len(char_tags.distinct_characters((p.get("tag_string_character") or "").split())) != 1:
                    continue
                kept += 1
                general.update({t.replace("_", " ") for t in (p.get("tag_string_general") or "").split()})
                copyright.update({t.replace("_", " ") for t in (p.get("tag_string_copyright") or "").split()})
            known[c] = {"posts": len(posts), "n": kept, "general": dict(general), "copyright": dict(copyright.most_common(3))}
        except Exception as e:      # recorded, not retried in a loop
            known[c] = {"error": type(e).__name__}
        if i % 25 == 0 or i == len(todo):
            save(known)
            print(f"  {i}/{len(todo)}  calls {api.calls}", flush=True)
    print("done:", len(known), "characters")


if __name__ == "__main__":
    main()
