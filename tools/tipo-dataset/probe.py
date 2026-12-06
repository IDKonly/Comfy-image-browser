import sqlite3, json, os, collections
DB = os.path.expandvars(r"$APPDATA/com.kill9.comfyview/.image_manager_v2.db").replace("\\","/")
c = sqlite3.connect(f"file:{DB}?mode=ro", uri=True)
row = c.execute("select path, raw from images where raw is not null and raw!='' "
                "and folder like '%896x1152%' limit 1").fetchone()
print("path:", row[0])
raw = row[1]
print("raw len:", len(raw))
print("raw head:", raw[:300].replace("\n"," "))
try:
    d = json.loads(raw)
    print("top-level type:", type(d).__name__, "keys:", list(d)[:20] if isinstance(d,dict) else len(d))
except Exception as e:
    print("not json:", e)
