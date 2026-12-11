"""Danbooru's word on each character tag of the pair prompts: its posts, and how many are tagged
1girl, 1boy and male_focus (genders.json, read by `multicast.py analyse`). Needs the lora dataset downloader's
client and its venv (curl_cffi); its credentials stay in its config.json and are never printed:

    "E:\\GEMINI workspace\\lora dataset downloader\\.venv\\Scripts\\python.exe" genders.py

Also the Danbooru dictionary helpers multicast.py uses (no numpy here, so that venv can run it).
"""
import csv
import json
import os
import sys

HERE = os.path.dirname(os.path.abspath(__file__))
APPDATA = os.path.join(os.environ.get("APPDATA", ""), "com.kill9.comfyview")
DANBOORU_CSV = os.path.join(APPDATA, "tags", "danbooru.csv")
DOWNLOADER = r"E:\GEMINI workspace\lora dataset downloader"
DAN_CACHE = os.path.join(APPDATA, "tags", "danbooru_cache")

_DEFAULT_DANBOORU_CSV = DANBOORU_CSV
_DICT = None
_DICT_KEY = None


def _danbooru_csv_path():
    if DANBOORU_CSV != _DEFAULT_DANBOORU_CSV:
        return DANBOORU_CSV
    try:
        from v3.store import resolve_danbooru_csv_path
        resolved = resolve_danbooru_csv_path()
        if resolved:
            return resolved
    except Exception:
        pass
    app_data = os.environ.get("COMFYVIEW_APP_DATA_DIR", "").strip()
    appdata = os.environ.get("APPDATA", "").strip()
    if app_data:
        same_as_roaming = bool(
            appdata
            and os.path.normcase(os.path.abspath(app_data)) == os.path.normcase(os.path.abspath(appdata))
            and os.path.basename(os.path.normpath(app_data)).lower() != "com.kill9.comfyview"
        )
        eff_app = app_data if not same_as_roaming else os.path.join(appdata, "com.kill9.comfyview")
    elif appdata:
        eff_app = os.path.join(appdata, "com.kill9.comfyview")
    else:
        eff_app = ""
    cands = []
    if eff_app:
        cands.append(os.path.join(eff_app, "tags", "danbooru.csv"))
    env_csv = os.environ.get("COMFYVIEW_BUNDLED_DANBOORU_CSV", "").strip()
    if env_csv:
        cands.append(env_csv)
    lex_bin = os.environ.get("COMFYVIEW_LEXICON_BIN", "").strip()
    if lex_bin:
        exe_dir = os.path.dirname(lex_bin)
        cands.append(os.path.join(exe_dir, "ai-composer", "tags", "danbooru.csv"))
        cands.append(os.path.join(exe_dir, "tags", "danbooru.csv"))
    if eff_app:
        cands.append(os.path.join(eff_app, "ai-composer", "tags", "danbooru.csv"))
    tools_dir = os.environ.get("COMFYVIEW_TOOLS_DIR", "").strip() or os.path.normpath(os.path.join(HERE, "..", "..", "tools"))
    cands.append(os.path.join(tools_dir, "v3", "kb", "danbooru.csv"))
    for p in cands:
        if p and os.path.isfile(p):
            return p
    return cands[0] if cands else ""


def danbooru_dict():
    """({name: category}, {alias: name}), names with spaces."""
    global _DICT, _DICT_KEY
    csv_path = _danbooru_csv_path()
    if not csv_path or not os.path.isfile(csv_path):
        return {}, {}
    try:
        mtime = os.path.getmtime(csv_path)
    except OSError:
        return {}, {}
    key = (csv_path, mtime)
    if _DICT is None or _DICT_KEY != key:
        cat, alias = {}, {}
        with open(csv_path, encoding="utf-8", errors="replace") as f:
            for r in csv.reader(f):
                if len(r) > 1 and r[1].strip().isdigit():
                    n = r[0].strip().lower().replace("_", " ")
                    cat[n] = int(r[1])
                    if len(r) > 3:
                        for a in r[3].split(","):
                            if a.strip():
                                alias.setdefault(a.strip().lower().replace("_", " "), n)
        _DICT = cat, alias
        _DICT_KEY = key
    return _DICT


def dan_name(t):
    cat, alias = danbooru_dict()
    u = t.replace("\\", "").strip()
    u = u if u in cat else alias.get(u, u)
    return u if u in cat else None


def main():
    sys.path.insert(0, DOWNLOADER)
    import char_tags
    roles = json.load(open(os.path.join(HERE, "roles.json"), encoding="utf-8"))["roles"]
    cat, _ = danbooru_dict()
    path = os.path.join(HERE, "genders.json")
    known = json.load(open(path, encoding="utf-8")) if os.path.exists(path) else {}
    # `male_focus` added later: a boy drawn with a girl in a sex scene still gets it, a girl seldom does
    todo = [t for t in roles if ("male focus" not in known.get(t, {}) and "error" not in known.get(t, {}))
            and cat.get(dan_name(t) or "") == 4]
    user, key = char_tags.load_credentials(os.path.join(DOWNLOADER, "config.json"))
    api = char_tags.DanbooruTagAPI(user, key, delay=0.4, cache_dir=DAN_CACHE)
    print(f"{len(todo)} character tags to ask ({'signed in' if user else 'anonymous'})", flush=True)
    for i, t in enumerate(todo, 1):
        tag = dan_name(t).replace(" ", "_")
        try:
            known[t] = {"tag": tag, "posts": api.count_posts(tag), "1girl": api.count_posts(f"{tag} 1girl"),
                        "1boy": api.count_posts(f"{tag} 1boy"), "male focus": api.count_posts(f"{tag} male_focus")}
        except Exception as e:  # recorded, not retried in a loop
            known[t] = {"tag": tag, "error": type(e).__name__}
        if i % 25 == 0 or i == len(todo):
            json.dump(known, open(path, "w", encoding="utf-8"), ensure_ascii=False, indent=0)
            print(f"  {i}/{len(todo)}  calls {api.calls}, cache {api.cache_hits}", flush=True)


if __name__ == "__main__":
    main()
