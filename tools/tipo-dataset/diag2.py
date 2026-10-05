import sqlite3, os, json, sys, collections
sys.path.insert(0, ".")
from pngmeta import read_meta
from extract import content_text
from normalize import tags_of
DB = os.path.expandvars(r"$APPDATA/com.kill9.comfyview/.image_manager_v2.db").replace("\\","/")
c = sqlite3.connect(f"file:{DB}?mode=ro", uri=True)
rows = [(p,q) for p,q in c.execute(
    "select path, prompt from images where (folder like '%896x1152%' or folder like '%tag screening%') and prompt is not null")
    if os.path.exists(p)]
print("on disk", len(rows))
db_prompts, node_sets, node_vals = set(), set(), collections.Counter()
miss = 0
for path, prompt in rows:
    db_prompts.add(prompt)
    try: g = json.loads(read_meta(path)["prompt"])
    except Exception: miss += 1; continue
    ct = content_text(g)
    for k, v in ct: node_vals[k] += 1
    tags = set()
    for _, v in ct: tags.update(tags_of(v))
    node_sets.add(frozenset(tags))
print("distinct DB prompts     :", len(db_prompts))
print("distinct node tag sets  :", len(node_sets))
print("graph unreadable        :", miss)
print("node usage:", node_vals.most_common(8))
