"""EmbeddingGemma 2 guesses at the layer of the tags the lexicon cannot place (roles_emb.json, read by
`analyse`).

The layers (user, 2026-10-08) are act, depiction, emotion, and what is left: looks (a person's body,
clothes, accessories) and scene. The first three belong to no one in particular, so a tag's sex never
has to be read from its name; that is where a name's embedding fails (stomach bulge read as a man's),
while what kind of thing a tag says is what it does well.

Trained on the tags the lexicon and the rules place: act (the act role), depiction (exposure),
emotion (expression), looks (character, clothing, accessory; names left out) and scene (composition,
concept). Run with the eg2 venv after `analyse`:

    "E:\\GEMINI workspace\\eg2-venv\\Scripts\\python.exe" embed_roles.py --emb <eg2_danbooru.npz>

The embeddings are of every Danbooru tag name, in danbooru.csv's order (EmbeddingGemma 2, 768 wide).
"""
import argparse
import collections
import csv
import json
import os
import sys

import numpy as np
from sklearn.linear_model import LogisticRegression
from sklearn.model_selection import StratifiedKFold, cross_val_predict

HERE = os.path.dirname(os.path.abspath(__file__))
sys.path.insert(0, HERE)
from genders import DANBOORU_CSV, danbooru_dict, dan_name  # noqa: E402

LAYER_OF = {"exposure": "depiction", "expression": "emotion", "character": "looks", "clothing": "looks",
            "accessory": "looks", "composition": "scene", "concept": "scene"}


def layer(r):
    """The layer the rules gave a tag, or None when they gave none to learn from."""
    if r["role"] == "act" and not r["why"].startswith(("embedding", "manual")):
        return "act"
    if r["role"] == "male" or r["why"].startswith(("embedding", "manual")):
        return None
    return LAYER_OF.get(r["component"])


def main():
    ap = argparse.ArgumentParser()
    ap.add_argument("--emb", required=True)
    args = ap.parse_args()
    order = [r[0].strip().lower().replace("_", " ") for r in
             csv.reader(open(DANBOORU_CSV, encoding="utf-8", errors="replace")) if r]
    row = {n: i for i, n in enumerate(order)}
    E = np.load(args.emb)["E"]
    assert len(E) == len(order), "the embeddings are not of this danbooru.csv"
    cat, _ = danbooru_dict()
    roles = json.load(open(os.path.join(HERE, "roles.json"), encoding="utf-8"))["roles"]
    X, y = [], []
    for t, r in roles.items():
        n = dan_name(t)
        lab = layer(r)
        if n is None or cat[n] != 0 or lab is None:
            continue
        X.append(E[row[n]])
        y.append(lab)
    X, y = np.array(X), np.array(y)
    clf = LogisticRegression(C=1.0, max_iter=3000, class_weight="balanced")
    cv = cross_val_predict(clf, X, y, cv=StratifiedKFold(5, shuffle=True, random_state=0))
    recall = {lab: round(float(np.mean(cv[y == lab] == lab)), 3) for lab in sorted(set(y))}
    clf.fit(X, y)
    cls = list(clf.classes_)
    out = {}
    for t, r in roles.items():
        n = dan_name(t)
        if n is None or cat[n] != 0:
            continue
        p = clf.predict_proba(E[row[n]][None])[0]
        k = int(np.argmax(p))
        out[t] = {"layer": cls[k], "p": round(float(p[k]), 3)}
    json.dump({"made": "EmbeddingGemma 2 tag-name embeddings + LogisticRegression(C=1, balanced)",
               "trained on": dict(collections.Counter(y.tolist())), "cv recall": recall, "predicted": out},
              open(os.path.join(HERE, "roles_emb.json"), "w", encoding="utf-8"), ensure_ascii=False, indent=0)
    print("trained on", dict(collections.Counter(y.tolist())), "cv recall", recall)


if __name__ == "__main__":
    main()
