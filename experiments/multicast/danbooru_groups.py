"""Danbooru's own sorting of its tags: the wiki's tag groups ("Tag group:Sex acts", "Tag group:Face
tags", "Tag group:Attire" ...), each a page of [[tag]] links under headings (user, 2026-10-09: the
clues for the role rules should already be in Danbooru).

    "E:\\GEMINI workspace\\lora dataset downloader\\.venv\\Scripts\\python.exe" danbooru_groups.py fetch
    python danbooru_groups.py map            # groups.json -> the roles, against the user's sheet

fetch: the index page `tag_groups` and every tag group it links (and the groups those link), through
the downloader's client and cache; writes groups.json {tag: [[group, heading], ...]}.
"""
import collections
import json
import os
import re
import sys

HERE = os.path.dirname(os.path.abspath(__file__))
sys.path.insert(0, HERE)
from genders import DAN_CACHE, DOWNLOADER, dan_name  # noqa: E402

LINK = re.compile(r"\[\[([^\]|#]+)(?:\|[^\]]*)?\]\]")
HEAD = re.compile(r"^h(\d)\.\s*(.+)$")


def norm(t):
    return t.strip().lower().replace("_", " ")


def page(api, title):
    d = api.get("wiki_pages.json", {"search[title]": title.replace(" ", "_"), "limit": 1})
    return d[0]["body"] if d else None


def fetch():
    sys.path.insert(0, DOWNLOADER)
    import char_tags
    user, key = char_tags.load_credentials(os.path.join(DOWNLOADER, "config.json"))
    api = char_tags.DanbooruTagAPI(user, key, delay=0.4, cache_dir=DAN_CACHE)
    todo, seen, out = ["tag groups"], set(), collections.defaultdict(list)
    pages = {}
    while todo:
        title = todo.pop(0)
        if title in seen:
            continue
        seen.add(title)
        body = page(api, title)
        if body is None:
            continue
        pages[title] = body
        heading = ""
        for line in body.splitlines():
            m = HEAD.match(line.strip())
            if m:
                heading = norm(LINK.sub(lambda x: x.group(1), m.group(2)))
            for link in LINK.findall(line):
                t = norm(link)
                if t.startswith("tag group:") or t.startswith("list of"):
                    if t not in seen and len(seen) < 600:
                        todo.append(t)
                elif title != "tag groups":
                    out[t].append([title, heading])
        print(f"  {len(seen)} pages, {len(out)} tags, {len(todo)} to go", flush=True)
    json.dump({"pages": sorted(pages), "tags": out}, open(os.path.join(HERE, "groups.json"), "w", encoding="utf-8"),
              ensure_ascii=False, indent=0)
    print(f"{len(pages)} pages, {len(out)} tags")


def implications():
    """Danbooru's active tag implications (`a` implies `b`: every `cowgirl position` post is a `girl on
    top` post): implications.json {antecedent: [consequents]}, names with spaces."""
    sys.path.insert(0, DOWNLOADER)
    import char_tags
    user, key = char_tags.load_credentials(os.path.join(DOWNLOADER, "config.json"))
    api = char_tags.DanbooruTagAPI(user, key, delay=0.4, cache_dir=DAN_CACHE)
    out = collections.defaultdict(list)
    page_no = 1
    while True:
        d = api.get("tag_implications.json", {"search[status]": "active", "limit": 1000, "page": page_no})
        if not d:
            break
        for x in d:
            out[norm(x["antecedent_name"])].append(norm(x["consequent_name"]))
        print(f"  page {page_no}: {sum(len(v) for v in out.values())} implications", flush=True)
        if len(d) < 1000 or page_no >= 200:
            break
        page_no += 1
    json.dump(out, open(os.path.join(HERE, "implications.json"), "w", encoding="utf-8"), ensure_ascii=False, indent=0)


if __name__ == "__main__":
    {"fetch": fetch, "implications": implications}[sys.argv[1]]()
