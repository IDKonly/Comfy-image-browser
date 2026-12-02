r"""B2 (review §2.4-1): the tagger's pooled 1024-d feature (before its tag head) for every user-labelled picture,
from a copy of the model with that tensor as a second output. Run with ComfyUI's Python, GPU, nothing else drawing:
    E:\ComfyUI_windows_portable_nvidia\python_embeded\python.exe tools\v3\poc\b2_embed.py
-> %APPDATA%\...\v3\embed_labelled.npz (render ids, vectors)."""
import os
import sqlite3
import sys

import numpy as np

HERE = os.path.dirname(os.path.abspath(__file__))
sys.path.insert(0, os.path.dirname(os.path.dirname(HERE)))
from v3.store import DATA, connect  # noqa: E402
from v3.tagger import Tagger, lend_cuda12  # noqa: E402
from v3.jobs import moved  # noqa: E402

OUT = os.path.join(DATA, "embed_labelled.npz")
MODEL = os.path.join(DATA, "wd-eva02-large-v3-embed.onnx")


def main():
    con = connect()
    rows = con.execute("""SELECT DISTINCT r.id, r.file FROM render r JOIN label l ON l.render_id = r.id
                          WHERE l.source IN ('user:eval', 'user:batch', 'user:feed')""").fetchall()
    done = dict(np.load(OUT, allow_pickle=True).items()) if os.path.exists(OUT) else {}
    have = set(done.get("ids", []))
    todo = [(rid, moved(con, {"file": f, "render": rid})) for rid, f in rows if rid not in have]
    lend_cuda12()
    import onnxruntime as ort
    s = ort.InferenceSession(MODEL, providers=["CUDAExecutionProvider", "CPUExecutionProvider"])
    inp = s.get_inputs()[0].name
    ids, vecs = list(done.get("ids", [])), list(done.get("vecs", []))
    print(len(todo), "to read on", s.get_providers()[0], flush=True)
    for i in range(0, len(todo), 16):
        chunk = todo[i:i + 16]
        arrs, ok = [], []
        for rid, f in chunk:
            try:
                arrs.append(Tagger.prepare(f)); ok.append(rid)
            except Exception:
                pass
        if not arrs:
            continue
        emb = s.run(["/core_model/fc_norm/LayerNormalization_output_0"], {inp: np.ascontiguousarray(np.stack(arrs))})[0]
        ids += ok
        vecs += list(emb.astype(np.float16))
        if (i // 16) % 50 == 0:
            np.savez(OUT, ids=np.array(ids), vecs=np.array(vecs))
            print(f"{len(ids)} read", flush=True)
    np.savez(OUT, ids=np.array(ids), vecs=np.array(vecs))
    print(len(ids), "vectors ->", OUT)


if __name__ == "__main__":
    main()
