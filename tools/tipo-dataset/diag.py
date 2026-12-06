import sqlite3, os, json, sys
sys.path.insert(0, ".")
from pngmeta import read_meta
from extract import content_text
DB = os.path.expandvars(r"$APPDATA/com.kill9.comfyview/.image_manager_v2.db").replace("\\","/")
c = sqlite3.connect(f"file:{DB}?mode=ro", uri=True)
rows = c.execute("select path, prompt from images where (folder like '%896x1152%' or folder like '%tag screening%') and prompt is not null").fetchall()
print("rows", len(rows))
on_disk = [(p,q) for p,q in rows if os.path.exists(p)]
print("on disk", len(on_disk))
out = open("diag.txt","w",encoding="utf-8")
seen=set(); shown=0
for path, prompt in on_disk:
    if prompt in seen: continue
    seen.add(prompt)
    try: g = json.loads(read_meta(path)["prompt"])
    except Exception as e:
        continue
    ct = content_text(g)
    out.write(f"--- {os.path.basename(path)}\n  DB: {prompt[:200]}\n")
    for k,v in ct: out.write(f"  NODE {k} = {v[:120]}\n")
    shown+=1
    if shown>=4: break
out.close()
print("distinct prompts on disk:", len(seen), "shown", shown)
print(open("diag.txt",encoding="utf-8").read().encode("ascii","replace").decode())
