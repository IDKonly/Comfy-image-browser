"""Isolated unit & integration tests for v3 prompt AI upgrades (Phases 1-2).
Never mutates live %APPDATA% models, SQLite DBs, or KB checkpoints.
"""
import collections
import contextlib
import json
import math
import os
import random
import shutil
import sqlite3
import subprocess
import sys
import tempfile
import threading
import time
import unittest
from http.server import BaseHTTPRequestHandler, HTTPServer
from types import SimpleNamespace
from unittest import mock

import numpy as np
import torch

HERE = os.path.dirname(os.path.abspath(__file__))
TOOLS = os.path.dirname(HERE)
os.environ.setdefault("COMFYVIEW_READONLY_CACHE", "1")
sys.path[:0] = [TOOLS, os.path.normpath(os.path.join(TOOLS, "..", "experiments", "multicast")), os.path.normpath(os.path.join(TOOLS, "..", "experiments", "autoloop"))]

from v3 import comfy_send, failure_ml, jobs, lora_lm, lora_retrain, ml_worker, pixai_eval, qwen_reranker, store  # noqa: E402
from v3.gen import Gen  # noqa: E402
from v3.lm import GIVEN, SPECIAL  # noqa: E402
from v3.lora_lm import CTX, MultiLoRAGPT, SUITE_DIR, train_lora_dpo  # noqa: E402
from v3.lora_produce import MultiLoRAArmProducer, default_policy, production  # noqa: E402
from v3.qwen_reranker import QwenRerankerNet  # noqa: E402
from v3.r10_round import Near  # noqa: E402
from v3.store import batch, clean_raw_prompt, connect, connection, record_generated_prompts, sha1, tags_of, vocab_hash_of  # noqa: E402


class TestStoreAndNormalization(unittest.TestCase):
    def test_clean_raw_prompt_and_vocab_hash_invariance(self):
        raw_comfy = (
            "masterpiece, best quality, <lora:my_style:0.8>, "
            "(smile:1.2), reze \\(chainsaw man\\), ((aqua_hair)), "
            "marsha \\(reverse:1999\\)\nBREAK\noutdoors, smile"
        )
        cleaned = clean_raw_prompt(raw_comfy)
        self.assertIn("reze (chainsaw man)", cleaned)
        self.assertIn("marsha (reverse:1999)", cleaned)
        self.assertIn("smile", cleaned)
        self.assertIn("aqua hair", cleaned)
        self.assertIn("outdoors", cleaned)
        # Deduplication & lora stripping
        self.assertEqual(cleaned.count("smile"), 1)
        self.assertFalse(any("lora:" in t for t in cleaned))

        vocab_set = {"smile", "aqua hair", "outdoors", "reze (chainsaw man)", "dress"}
        h1 = vocab_hash_of("solo", ["1girl", "solo", "reze (chainsaw man)", "outdoors", "smile", "aqua hair"], vocab_set)
        h2 = vocab_hash_of("solo", cleaned + ["masterpiece", "unknown_artist"], vocab_set)
        self.assertEqual(h1, h2)

    def test_ledger_write_isolated_db(self):
        with tempfile.TemporaryDirectory() as tmp:
            db_path = os.path.join(tmp, "test.sqlite")
            con = connect(db_path)
            n = record_generated_prompts(con, [{
                "text": "1girl, solo, smile, outdoors",
                "cast": "solo",
                "vocab_hash": "abc123",
                "arm": "explore_ts",
                "w_ts": 0.7,
                "w_keep": 0.3,
                "w_fail": 0.6,
                "novel_bonus": 1.8,
                "character_lock": "hatsune miku",
            }])
            self.assertEqual(n, 1)
            row = con.execute("SELECT arm, character_lock FROM generated_prompt").fetchone()
            self.assertEqual(row, ("explore_ts", "hatsune miku"))
            con.close()


@unittest.skipUnless(os.path.exists(os.path.join(SUITE_DIR, "best.pt")), "live Multi-LoRA suite missing")
class TestLiveReadOnlyProducer(unittest.TestCase):
    def test_character_lock_preserves_custom_trigger_blocks_her_conflicts_and_varies_scenes(self):
        prod = production(random.Random(100), device="cpu", state_path=None)
        try:
            char_req = ["hatsune miku", "aqua hair", "my_custom_trigger_xyz"]
            allowed_eye_expr = {"closed eyes", "half-closed eyes", "open eyes"}
            prompts = []
            for idx in range(3):
                prod.rng = random.Random(200 + idx)
                T = prod.one("solo", character=char_req, n_cand=4, explore=0.0, anti_near=True)
                prompts.append(T)
                s = set(T)
                self.assertIn("hatsune miku", s)
                self.assertIn("aqua hair", s)
                self.assertIn("my_custom_trigger_xyz", s)
                # No her_mask tags (e.g. conflicting hair/eye colors) outside character_lock
                for t in T:
                    if t in {"1girl", "solo"} or t in set(char_req) or t in allowed_eye_expr:
                        continue
                    if t in prod.ix:
                        self.assertFalse(prod.her_mask[prod.ix[t]], f"unexpected her_mask tag generated: {t}")

            scenes = [frozenset(T) - set(char_req) - {"1girl", "solo"} for T in prompts]
            self.assertGreater(len(set(scenes)), 1, "expected non-character scene tags to vary across draws")
        finally:
            prod.close()

    def test_explore_exploit_arm_switching_and_batch_diversity(self):
        with tempfile.TemporaryDirectory() as tmp:
            state_path = os.path.join(tmp, "state.json")
            prod = production(random.Random(321), device="cpu", state_path=state_path)
            try:
                arms = set()
                for idx in range(6):
                    prod.rng = random.Random(500 + idx)
                    prod.one("solo", n_cand=2, explore=0.5, anti_near=True)
                    arms.add(prod.last_meta["arm"])
                prod.save()
                self.assertTrue(os.path.exists(state_path))
                self.assertGreaterEqual(len(arms), 2, f"expected explore+exploit arms, saw {arms}")
            finally:
                prod.close()


class TestDPOAndGateAndRollback(unittest.TestCase):
    def test_train_lora_dpo_updates_keep_only_with_finite_loss(self):
        base_tags = [
            "blue hair", "long hair", "smile", "blush", "dress", "ribbon",
            "outdoors", "indoors", "classroom", "standing", "sitting", "looking at viewer",
        ]
        vocab = SPECIAL + GIVEN + base_tags
        ix = {t: i for i, t in enumerate(vocab)}
        V = len(vocab)
        comp_meta = {
            "n_heads": 4,
            "n_mods": 4,
            "n_facets": 4,
            "head_ids": [i % 4 for i in range(V)],
            "mod1_ids": [0] * V,
            "mod2_ids": [0] * V,
            "facet_ids": [i % 4 for i in range(V)],
        }
        torch.manual_seed(7)
        net = MultiLoRAGPT(V, comp_meta, dim=24, layers=2, heads=2, r=4)
        base_tok_before = net.tok.weight.detach().clone()
        keep_before = {k: v.detach().clone() for k, v in net.loras["keep"].state_dict().items()}

        def mk(tags):
            return {"cast": "solo", "rating": "sfw", "stage": None, "tags": tags, "steps": [0, 0, 2, 4, 5, 7]}

        pairs = [(mk(["blue hair", "long hair", "outdoors", "dress", "smile", "ribbon"]),
                  mk(["blue hair", "long hair", "indoors", "standing", "blush", "classroom"])) for _ in range(12)]
        sd, m = train_lora_dpo(net, pairs, ix, ix["<pad>"], "cpu", random.Random(1), max_ep=2, batch_size=4, min_pairs=4)
        self.assertFalse(m.get("skipped"))
        self.assertTrue(math.isfinite(m["val_nll"]))
        self.assertTrue(torch.equal(net.tok.weight, base_tok_before), "base weights must stay frozen")
        changed = any(not torch.equal(sd[k], keep_before[k]) for k in keep_before)
        self.assertTrue(changed, "expected LoRA_keep weights to update during DPO")

    def test_verify_staged_gate_and_rollback(self):
        metrics_ok = {
            "keep_nll": {"old": 3.30, "new": 3.25},
            "dpo": {"skipped": False, "pref_acc": 0.62},
            "critic": {"old_trash_auc": 0.84, "new_trash_auc": 0.85, "old_keep_auc": 0.72, "new_keep_auc": 0.73},
        }
        sim_good_base = {"unique_tag_ratio": 0.40, "near_copy_rate": 0.08, "mean_pred_trash": 0.02}
        sim_good_new = {"unique_tag_ratio": 0.41, "near_copy_rate": 0.06, "mean_pred_trash": 0.018}
        with mock.patch.object(lora_retrain, "_simulate_eval", side_effect=[sim_good_base, sim_good_new]):
            passed, reasons, _ = lora_retrain.verify_staged("a", "b", "c", "d", metrics_ok)
        self.assertTrue(passed, f"unexpected rejection: {reasons}")
        self.assertEqual(reasons, [])

        sim_bad_new = {"unique_tag_ratio": 0.25, "near_copy_rate": 0.30, "mean_pred_trash": 0.06}
        metrics_bad = {
            "keep_nll": {"old": 3.20, "new": 3.35},
            "dpo": {"skipped": False, "pref_acc": 0.45},
            "critic": {"old_trash_auc": 0.85, "new_trash_auc": 0.78, "old_keep_auc": 0.72, "new_keep_auc": 0.72},
        }
        with mock.patch.object(lora_retrain, "_simulate_eval", side_effect=[sim_good_base, sim_bad_new]):
            passed, reasons, _ = lora_retrain.verify_staged("a", "b", "c", "d", metrics_bad)
        self.assertFalse(passed)
        self.assertGreaterEqual(len(reasons), 5)

        # Rollback & path-traversal safety inside isolated tempdir (including qwen_reranker.pt)
        with tempfile.TemporaryDirectory() as tmp:
            suite_dir = os.path.join(tmp, "suite")
            snap_dir = os.path.join(suite_dir, "prev_20261129_180000")
            kb_dir = os.path.join(tmp, "kb")
            critic_path = os.path.join(kb_dir, "failure_ml.pt")
            reranker_path = os.path.join(kb_dir, "qwen_reranker.pt")
            os.makedirs(snap_dir)
            os.makedirs(kb_dir)
            for p, content in (
                (os.path.join(suite_dir, "best.pt"), "new_model"),
                (os.path.join(suite_dir, "corpus.json"), "{}"),
                (critic_path, "new_critic"),
                (reranker_path, "new_reranker"),
                (os.path.join(snap_dir, "best.pt"), "old_model"),
                (os.path.join(snap_dir, "corpus.json"), '{"v":1}'),
                (os.path.join(snap_dir, "failure_ml.pt"), "old_critic"),
                (os.path.join(snap_dir, "qwen_reranker.pt"), "old_reranker"),
            ):
                with open(p, "w", encoding="utf-8") as f:
                    f.write(content)

            with self.assertRaises(ValueError):
                lora_retrain.rollback_snapshot("../escape", suite_dir=suite_dir, critic_path=critic_path,
                                               reranker_path=reranker_path)

            with connection(os.path.join(tmp, "db.sqlite")) as con:
                res = lora_retrain.rollback_snapshot("prev_20261129_180000", suite_dir=suite_dir, critic_path=critic_path,
                                                     reranker_path=reranker_path, con=con)
            self.assertEqual(res["status"], "rolled_back")
            with open(os.path.join(suite_dir, "best.pt"), encoding="utf-8") as f:
                self.assertEqual(f.read(), "old_model")
            with open(critic_path, encoding="utf-8") as f:
                self.assertEqual(f.read(), "old_critic")
            with open(reranker_path, encoding="utf-8") as f:
                self.assertEqual(f.read(), "old_reranker")
            self.assertTrue(os.path.isdir(os.path.join(suite_dir, res["backup"])))

    def test_qwen_reranker_net_and_gate_check(self):
        net = QwenRerankerNet()
        out = net(torch.randn(3, 1024), torch.randn(3, 8))
        self.assertEqual(tuple(out.shape), (3, 3))
        self.assertTrue(torch.isfinite(out).all())

        sim_ok = {"unique_tag_ratio": 0.40, "near_copy_rate": 0.05, "mean_pred_trash": 0.01}
        bad_q = {"qwen_reranker": {"old_keep_auc": 0.89, "new_keep_auc": 0.85}}
        with mock.patch.object(lora_retrain, "_simulate_eval", side_effect=[sim_ok, sim_ok]):
            passed, reasons, _ = lora_retrain.verify_staged("a", "b", "c", "d", bad_q)
        self.assertFalse(passed)
        self.assertTrue(any("qwen_keep_auc" in r for r in reasons))

    def test_fit_critic_staged_excludes_old_trained_rounds_from_holdout(self):
        with tempfile.TemporaryDirectory() as tmp:
            old_path = os.path.join(tmp, "old_critic.pt")
            new_path = os.path.join(tmp, "new_critic.pt")
            vocab = ["<pad>", "smile", "outdoors", "dress", "blush", "indoors"]
            comp = {"n_heads": 4, "n_mods": 2, "n_facets": 4, "head_ids": [i % 4 for i in range(6)],
                    "mod1_ids": [0] * 6, "mod2_ids": [0] * 6, "facet_ids": [i % 4 for i in range(6)]}
            old_rows = [
                {"round": "r1", "slot": i, "cast": "solo",
                 "tags": ["smile", "outdoors"] if i % 2 == 0 else ["blush", "indoors"],
                 "all": ["1girl", "solo", "smile", "outdoors"] if i % 2 == 0 else ["1girl", "solo", "blush", "indoors"],
                 "fail": None, "trash": int(i % 5 == 0), "keep": int(i % 2 == 0)}
                for i in range(80)
            ]
            unseen_rows = [
                {"round": "r9", "slot": i, "cast": "solo",
                 "tags": ["smile", "dress"] if i % 2 == 0 else ["blush", "indoors"],
                 "all": ["1girl", "solo", "smile", "dress"] if i % 2 == 0 else ["1girl", "solo", "blush", "indoors"],
                 "fail": None, "trash": int(i % 4 == 0), "keep": int(i % 2 == 0)}
                for i in range(220)
            ]
            all_rows = old_rows + unseen_rows
            failure_ml._save_critic_checkpoint(
                failure_ml.InteractionCriticNet(len(vocab), comp), vocab, comp, {}, len(old_rows), old_path,
                trained_rounds={"r1"}, oos_metrics={"trash_auc": 0.7, "keep_auc": 0.7}
            )
            with mock.patch.object(failure_ml, "load_all_datasets", return_value=all_rows):
                m = failure_ml.fit_critic_staged(
                    new_path, current_model_path=old_path, device="cpu", epochs=2
                )
            self.assertEqual(m["compare_mode"], "unseen_direct")
            self.assertGreater(m["n_holdout"], 0)
            self.assertLessEqual(m["n_holdout"], 80)


class TestFastGenerationEquivalence(unittest.TestCase):
    def test_kv_cache_matches_full_forward(self):
        vocab = SPECIAL + GIVEN + [f"tag_{i}" for i in range(20)]
        V = len(vocab)
        comp = {
            "n_heads": 4,
            "n_mods": 3,
            "n_facets": 4,
            "head_ids": [i % 4 for i in range(V)],
            "mod1_ids": [i % 3 for i in range(V)],
            "mod2_ids": [0] * V,
            "facet_ids": [i % 4 for i in range(V)],
        }
        torch.manual_seed(11)
        net = MultiLoRAGPT(V, comp, dim=24, layers=2, heads=4, dropout=0.0, r=4)
        for name in ("ts", "keep", "fail"):
            for p in net.loras[name].parameters():
                with torch.no_grad():
                    p.normal_(0.0, 0.05)
        net.set_lora_weights(ts=0.5, keep=0.5, fail=0.6)
        net.freeze_for_generation()
        net.eval()

        seqs = [[1, 3, 5, 18, 20], [1, 4, 6, 19, 21, 23, 25]]
        P = max(len(s) for s in seqs)
        pad_id = vocab.index("<pad>")
        x0 = torch.full((2, P), pad_id, dtype=torch.long)
        pos0 = torch.zeros((2, P), dtype=torch.long)
        valid_mask = torch.zeros((2, CTX), dtype=torch.bool)
        cur_len = []
        for i, seq in enumerate(seqs):
            L = len(seq)
            cur_len.append(L)
            pad_n = P - L
            x0[i, pad_n:] = torch.tensor(seq, dtype=torch.long)
            pos0[i, pad_n:] = torch.arange(L, dtype=torch.long)
            valid_mask[i, pad_n:P] = True

        with torch.no_grad():
            kv_logits, kv_state = net.prefill_kv(x0, pos0, valid_mask)
            for b, seq in enumerate(seqs):
                ref = net(torch.tensor([seq], dtype=torch.long))[0, -1]
                self.assertLess(float((kv_logits[b] - ref).abs().max()), 1e-4)

            next_tokens = [[26, 27], [28, 29], [30, 31]]
            for toks in next_tokens:
                seqs = [seqs[0] + [toks[0]], seqs[1] + [toks[1]]]
                valid_mask[:, kv_state[2]] = True
                nxt = torch.tensor(toks, dtype=torch.long).unsqueeze(1)
                pos = torch.tensor(cur_len, dtype=torch.long).unsqueeze(1)
                kv_logits, kv_state = net.step_kv(nxt, pos, valid_mask, kv_state)
                cur_len = [c + 1 for c in cur_len]
                for b, seq in enumerate(seqs):
                    ref = net(torch.tensor([seq], dtype=torch.long))[0, -1]
                    self.assertLess(float((kv_logits[b] - ref).abs().max()), 1e-4)

    def test_critic_score_batch_and_step_tables_match_reference(self):
        with tempfile.TemporaryDirectory() as tmp:
            vocab = ["<pad>", "smile", "blush", "dress", "outdoors", "classroom"]
            comp = {
                "n_heads": 4,
                "n_mods": 2,
                "n_facets": 4,
                "head_ids": [i % 4 for i in range(len(vocab))],
                "mod1_ids": [0] * len(vocab),
                "mod2_ids": [0] * len(vocab),
                "facet_ids": [i % 4 for i in range(len(vocab))],
            }
            torch.manual_seed(17)
            net = failure_ml.InteractionCriticNet(len(vocab), comp)
            for p in net.parameters():
                with torch.no_grad():
                    p.add_(torch.randn_like(p) * 0.05)
            path = os.path.join(tmp, "critic.pt")
            toxic = {("blush", "dress"): 3.0, ("classroom", "outdoors"): 2.0}
            failure_ml._save_critic_checkpoint(net, vocab, comp, toxic, 100, path)

            critic = failure_ml.FailurePreferenceCritic(path)
            prompts = [
                ["1girl", "solo", "smile", "dress", "blush"],
                ["1girl", "1boy", "hetero", "classroom", "outdoors"],
                ["1girl", "solo"],
                ["1girl", "1boy", "hetero", "unseen_tag", "smile"],
            ]
            batch_res = critic.score_batch(prompts)
            self.assertEqual(len(batch_res), len(prompts))
            for T, got in zip(prompts, batch_res):
                tags = [t.replace("_", " ").strip() for t in T if t not in failure_ml.CAST_TAGS]
                ids = [critic.ix[t] for t in dict.fromkeys(tags) if t in critic.ix and critic.ix[t] > 0]
                sf = failure_ml.scene_features(T)
                with torch.no_grad():
                    ref_lg = critic.net(
                        torch.tensor([ids if ids else [0]], dtype=torch.long),
                        torch.tensor([sf], dtype=torch.float32),
                    )[0].numpy()
                c_set = set(ids)
                tox_cnt = sum(
                    1 for cid in c_set for sib, _ in critic.toxic_adj.get(cid, ()) if sib in c_set and cid < sib
                )
                ref_lg[1] += 0.25 * tox_cnt
                self.assertAlmostEqual(got["logit_trash"], float(ref_lg[1]), places=4)
                self.assertAlmostEqual(got["logit_keep"], float(ref_lg[2]), places=4)
                self.assertEqual(got["toxic_pairs"], tox_cnt)

            target_vocab = ["<pad>", "<bos>", "dress", "smile", "blush", "unknown", "outdoors", "classroom"]
            target_map = critic.map_to_target_vocab(target_vocab)
            tbl = critic.build_step_tables(target_vocab, device="cpu")
            for chosen_tags in ([], ["blush"], ["blush", "dress"], ["classroom", "smile"]):
                for is_pair in (False, True):
                    ref_tr, ref_kp = critic.marginal_step_delta(chosen_tags, target_map, is_pair=is_pair)
                    cidx = 1 if is_pair else 0
                    sum_v_tr = torch.zeros(tbl["dim"])
                    sum_v_kp = torch.zeros(tbl["dim"])
                    tox_b = torch.zeros(len(target_vocab))
                    cnt = 0
                    for t in chosen_tags:
                        k = target_vocab.index(t)
                        if tbl["has_cid"][k]:
                            sum_v_tr += tbl["v_mat_tr"][k]
                            sum_v_kp += tbl["v_mat_kp"][k]
                            cnt += 1
                            for sib_ti, val in tbl["toxic_adj_target"].get(k, ()):
                                tox_b[sib_ti] += val
                    d_tr = tbl["w_tr"][cidx] + tox_b
                    d_kp = tbl["w_kp"][cidx].clone()
                    if cnt > 0:
                        mv_tr = sum_v_tr / cnt
                        mv_kp = sum_v_kp / cnt
                        d_tr = d_tr + mv_tr @ (tbl["v_tr_pair_T"] if is_pair else tbl["v_tr_solo_T"])
                        d_kp = d_kp + mv_kp @ (tbl["v_kp_pair_T"] if is_pair else tbl["v_kp_solo_T"])
                    self.assertLess(float(np.abs(d_tr.numpy() - ref_tr).max()), 1e-5)
                    self.assertLess(float(np.abs(d_kp.numpy() - ref_kp).max()), 1e-5)

    def test_sparse_near_matches_exact_jaccard(self):
        lines = [
            ("solo", ["smile", "outdoors", "dress", "ribbon"]),
            ("solo", ["blush", "indoors", "sitting"]),
            ("pair", ["kiss", "classroom", "looking at viewer", "hug"]),
        ]
        near = Near(lines)
        queries_solo = [
            frozenset(["smile", "outdoors", "dress"]),
            frozenset(["unseen_tag", "another_unseen"]),
            frozenset(),
            frozenset(["kiss", "classroom", "hug"]),
        ]
        batch_vals = near.max_jaccard_batch("solo", queries_solo)
        for q, got in zip(queries_solo, batch_vals):
            brute = 0.0
            for c, ref_s in near.ref:
                if c == "solo" and (q | ref_s):
                    brute = max(brute, len(q & ref_s) / len(q | ref_s))
            brute = round(brute, 3)
            self.assertEqual(got, brute)
            self.assertEqual(near("solo", q), brute)

    @unittest.skipUnless(
        torch.cuda.is_available()
        and os.path.exists(qwen_reranker.QWEN_WEIGHTS)
        and os.path.exists(qwen_reranker.EMB_CACHE_PATH),
        "live Qwen3 weights or cached embeddings missing",
    )
    def test_fast_qwen3_matches_cached_embeddings(self):
        from v3.store import DB

        z = np.load(qwen_reranker.EMB_CACHE_PATH, allow_pickle=True)
        cache = {str(pid): vec.astype(np.float32) for pid, vec in zip(z["pids"], z["emb"])}
        samples = []
        with contextlib.closing(sqlite3.connect(f"file:{DB}?mode=ro", uri=True)) as con:
            for (raw_txt,) in con.execute("SELECT text FROM prompt LIMIT 200"):
                T = [t.replace("_", " ").strip() for t in tags_of(raw_txt) if t.strip()]
                txt = ", ".join(T)
                pid = sha1(txt)
                if pid in cache:
                    samples.append((txt, cache[pid]))
                    if len(samples) >= 4:
                        break
        self.assertGreaterEqual(len(samples), 1, "no matching prompt found in qwen3 cache")

        model, tok = qwen_reranker.load_qwen3_encoder("cuda")
        try:
            got = qwen_reranker._encode_prompts(
                model, tok, [s[0] for s in samples], batch_size=len(samples), device="cuda"
            ).astype(np.float32)
        finally:
            del model
            torch.cuda.empty_cache()

        for (_, ref), g in zip(samples, got):
            cos = float(np.dot(ref, g) / (np.linalg.norm(ref) * np.linalg.norm(g) + 1e-8))
            self.assertGreaterEqual(cos, 0.999, f"cosine similarity too low: {cos}")


class TestComfySend(unittest.TestCase):
    def test_comfy_send_build_graph_and_escaping(self):
        self.assertEqual(
            comfy_send.escape_prompt("1girl, yuuka (blue archive), \\(already\\)"),
            "1girl, yuuka \\(blue archive\\), \\(already\\)",
        )
        sub = comfy_send.sanitize_subfolder("auto screening/../../v3auto/{date}/")
        self.assertTrue(sub.startswith("auto screening/v3auto/"))
        self.assertNotIn("..", sub)

        # Graph 1: CLIPTextEncode + SaveImage fallback + TextQueueLine + RuleBasedPromptModifier bypass
        tpl_clip = {
            "1": {"class_type": "TextQueueLine", "inputs": {"text": "old"}},
            "10": {"class_type": "DF_Text", "inputs": {"Text": "kept input"}},
            "2": {
                "class_type": "RuleBasedPromptModifier",
                "inputs": {"original_prompt": ["10", 0], "rules": "x", "trigger_prompt": ""},
            },
            "3": {"class_type": "CLIPTextEncode", "inputs": {"text": ["2", 0], "clip": ["9", 0]}},
            "4": {"class_type": "CLIPTextEncode", "inputs": {"text": "raw positive", "clip": ["9", 0]}},
            "5": {"class_type": "EmptyLatentImage", "inputs": {"width": 512, "height": 512, "batch_size": 1}},
            "6": {"class_type": "KSampler", "inputs": {"positive": ["4", 0], "seed": 1}},
            "7": {"class_type": "SaveImage", "inputs": {"filename_prefix": "old", "images": ["8", 0]}},
        }
        g = comfy_send.build_prompt_graph(
            tpl_clip, None, "1girl, solo, marsha (reverse:1999), smile", 123456, "v3auto/test", "img_001", 896, 1152
        )
        self.assertNotIn("1", g)
        self.assertNotIn("2", g)
        self.assertEqual(g["3"]["inputs"]["text"], ["10", 0])
        self.assertEqual(g["4"]["inputs"]["text"], "1girl, solo, marsha \\(reverse:1999\\), smile")
        self.assertEqual(g["5"]["inputs"]["width"], 896)
        self.assertEqual(g["5"]["inputs"]["height"], 1152)
        self.assertEqual(g["6"]["inputs"]["seed"], 123456)
        self.assertEqual(g["7"]["inputs"]["filename_prefix"], "v3auto/test/img_001")

        # Graph 2: Live week1 template (if available) preserves dimensions when width/height omitted
        api_file = os.path.join(comfy_send.DEFAULT_TEMPLATE_DIR, "template_api.json")
        if os.path.exists(api_file):
            tpl_api, tpl_ui = comfy_send.load_template(None)
            g2 = comfy_send.build_prompt_graph(
                tpl_api, tpl_ui, "1girl, solo, smile, outdoors", 999888, "auto screening/v3auto/2026-11-29", "shot_1"
            )
            saver = next(n for n in g2.values() if n["class_type"] in ("Image Saver Simple", "Image Saver"))
            self.assertEqual(saver["inputs"]["path"], "auto screening/v3auto/2026-11-29")
            self.assertEqual(saver["inputs"]["filename"], "shot_1")

    def test_comfy_send_http_roundtrip(self):
        received = []

        class Handler(BaseHTTPRequestHandler):
            def log_message(self, fmt, *args):
                return

            def do_GET(self):
                if self.path == "/queue":
                    body = json.dumps({"queue_running": [], "queue_pending": [["x", "p0"]]}).encode()
                    self.send_response(200)
                    self.send_header("Content-Type", "application/json")
                    self.end_headers()
                    self.wfile.write(body)
                else:
                    self.send_response(404)
                    self.end_headers()

            def do_POST(self):
                if self.path == "/prompt":
                    length = int(self.headers.get("Content-Length", "0"))
                    payload = json.loads(self.rfile.read(length).decode("utf-8"))
                    received.append(payload)
                    body = json.dumps({"prompt_id": f"pid-{len(received)}", "node_errors": {}}).encode()
                    self.send_response(200)
                    self.send_header("Content-Type", "application/json")
                    self.end_headers()
                    self.wfile.write(body)
                else:
                    self.send_response(404)
                    self.end_headers()

        tpl_json = {
            "4": {"class_type": "CLIPTextEncode", "inputs": {"text": ""}},
            "5": {"class_type": "EmptyLatentImage", "inputs": {"width": 896, "height": 1152}},
            "6": {"class_type": "KSampler", "inputs": {"positive": ["4", 0], "seed": 1}},
            "7": {"class_type": "SaveImage", "inputs": {"filename_prefix": "init"}},
        }
        server = HTTPServer(("127.0.0.1", 0), Handler)
        port = server.server_address[1]
        thread = threading.Thread(target=server.serve_forever, daemon=True)
        thread.start()
        try:
            with tempfile.TemporaryDirectory() as tmp:
                tpl_path = os.path.join(tmp, "tpl.json")
                with open(tpl_path, "w", encoding="utf-8") as f:
                    json.dump(tpl_json, f)
                url = f"http://127.0.0.1:{port}"
                st = comfy_send.check_status(url)
                self.assertTrue(st["reachable"])
                self.assertEqual(st["pending"], 1)

                res = comfy_send.send_prompts(
                    [
                        "1girl, solo, smile",
                        "1girl, solo, yuuka (blue archive), blush",
                        "1girl, 1boy, hetero, classroom",
                    ],
                    url=url,
                    template_path=tpl_path,
                    subfolder="auto screening/v3auto/2026-11-29",
                    seed_base=77,
                )
                self.assertEqual(res["queued"], 3)
                self.assertEqual(res["failed"], 0)
                self.assertEqual(len(received), 3)
                self.assertEqual(
                    received[1]["prompt"]["4"]["inputs"]["text"],
                    "1girl, solo, yuuka \\(blue archive\\), blush",
                )
                seeds = {r["prompt"]["6"]["inputs"]["seed"] for r in received}
                self.assertEqual(len(seeds), 3)
        finally:
            server.shutdown()
            server.server_close()


class TestJobsLifecycle(unittest.TestCase):
    def test_exhausted_retries_and_stale_sweep_transition_to_failed(self):
        with tempfile.TemporaryDirectory() as tmp:
            db_path = os.path.join(tmp, "jobs.sqlite")
            with connection(db_path) as con:
                with batch(con):
                    jid1 = jobs.enqueue(con, "render", "k1", {"x": 1})
                    jid2 = jobs.enqueue(con, "render", "k2", {"x": 2})

                # Exhaust MAX_ATTEMPTS via claim + finish(..., ok=False)
                for attempt in range(jobs.MAX_ATTEMPTS):
                    claimed = jobs.claim(con, "render", 10)
                    self.assertTrue(any(j == jid1 for j, _ in claimed))
                    with batch(con):
                        jobs.finish(con, jid1, {"err": f"fail_{attempt}"}, ok=False)
                        if attempt == 0:
                            # Put jid2 into stale running state on attempt == MAX_ATTEMPTS
                            con.execute(
                                "UPDATE job SET status = 'running', attempts = ?, beat = ? WHERE id = ?",
                                (jobs.MAX_ATTEMPTS, time.time() - jobs.STALE - 10, jid2),
                            )
                        elif attempt < jobs.MAX_ATTEMPTS - 1:
                            pass

                row1 = con.execute("SELECT status, attempts FROM job WHERE id = ?", (jid1,)).fetchone()
                row2 = con.execute("SELECT status, attempts FROM job WHERE id = ?", (jid2,)).fetchone()
                self.assertEqual(row1, ("failed", jobs.MAX_ATTEMPTS))
                self.assertEqual(row2, ("failed", jobs.MAX_ATTEMPTS))
                self.assertEqual(jobs.claim(con, "render", 10), [])
                # beat([]) is a safe no-op
                jobs.beat(con, [])

    def test_work_tag_unreadable_marks_failed_and_heartbeat_updates_beat(self):
        with tempfile.TemporaryDirectory() as tmp:
            db_path = os.path.join(tmp, "tag_jobs.sqlite")
            bad_png = os.path.join(tmp, "corrupt.png")
            with open(bad_png, "wb") as f:
                f.write(b"not-a-png")

            class FakeTagger:
                device = "CPU"

                def read(self, paths):
                    time.sleep(0.18)
                    return [None for _ in paths]

            with connection(db_path) as con:
                with batch(con):
                    rid = store.add_render(con, "1girl, solo, smile", 1, "wf", "src", file=bad_png)
                    jid = jobs.enqueue(con, "tag", rid, {"render": rid, "file": bad_png})

                beats_seen = []
                orig_beat = jobs.beat

                def spy_beat(bcon, ids):
                    orig_beat(bcon, ids)
                    beats_seen.append(list(ids))

                with mock.patch("v3.tagger.Tagger", return_value=FakeTagger()), \
                     mock.patch.object(jobs, "beat", side_effect=spy_beat):
                    jobs.work_tag(con, size=4, heartbeat_secs=0.04)

                status, attempts, res_json = con.execute(
                    "SELECT status, attempts, result FROM job WHERE id = ?", (jid,)
                ).fetchone()
                self.assertEqual(status, "failed")
                self.assertEqual(attempts, jobs.MAX_ATTEMPTS)
                self.assertEqual(json.loads(res_json), {"error": "unreadable", "file": bad_png})
                self.assertGreaterEqual(len(beats_seen), 1, "expected heartbeat thread to call beat()")


class TestStorePooling(unittest.TestCase):
    def test_thread_local_reuse_cross_thread_isolation_savepoints_and_cleanup(self):
        with tempfile.TemporaryDirectory() as tmp:
            db_path = os.path.join(tmp, "pooled.sqlite")
            c1 = connect(db_path)
            c2 = connect(db_path)
            self.assertIs(c1, c2)

            other_ids = []

            def _worker():
                oc = connect(db_path)
                other_ids.append(id(oc))
                oc.close()

            th = threading.Thread(target=_worker)
            th.start()
            th.join()
            self.assertEqual(len(other_ids), 1)
            self.assertNotEqual(other_ids[0], id(c1))

            # Nested batch savepoint: inner error rolls back inner only
            with batch(c1):
                store.add_prompt(c1, "1girl, solo, smile")
                try:
                    with batch(c1):
                        store.add_prompt(c1, "1girl, solo, frown")
                        raise RuntimeError("boom")
                except RuntimeError:
                    pass
                with batch(c1):
                    store.add_prompt(c1, "1girl, solo, blush")

            texts = {r[0] for r in c1.execute("SELECT text FROM prompt").fetchall()}
            self.assertIn("1girl, solo, smile", texts)
            self.assertIn("1girl, solo, blush", texts)
            self.assertNotIn("1girl, solo, frown", texts)

            c1.close()
            c3 = connect(db_path)
            self.assertIsNot(c1, c3)
            c3.close()
        # Bare relative filename without directory component must not crash os.makedirs
        with connection(":memory:") as mem:
            with batch(mem):
                store.add_prompt(mem, "1girl, solo")
            self.assertEqual(mem.execute("SELECT count(*) FROM prompt").fetchone()[0], 1)


class TestLoraProduceMasking(unittest.TestCase):
    def test_char_lock_must_does_not_unmask_never_ban_cum_or_solo_other(self):
        vocab = SPECIAL + GIVEN + [
            "hatsune miku", "aqua hair", "blue eyes", "smile",
            "bad anatomy", "cum in pussy", "poking another's breast", "glasses", "outdoors",
        ]
        ix = {t: i for i, t in enumerate(vocab)}
        V = len(vocab)
        comp = {
            "n_heads": 4, "n_mods": 2, "n_facets": 4,
            "head_ids": [i % 4 for i in range(V)],
            "mod1_ids": [0] * V,
            "mod2_ids": [0] * V,
            "facet_ids": [i % 4 for i in range(V)],
        }
        torch.manual_seed(3)
        prod = MultiLoRAArmProducer.__new__(MultiLoRAArmProducer)
        prod.rng = random.Random(5)
        prod.dev = "cpu"
        prod.vocab = vocab
        prod.vocab_set = set(vocab)
        prod.ix = ix
        prod._eos_id = ix["<eos>"]
        prod._pad_id = ix["<pad>"]
        prod.w_ts, prod.w_keep, prod.w_fail, prod.w_ml_step, prod.novel_bonus = 0.3, 0.7, 0.6, 0.0, 0.0
        prod.net = MultiLoRAGPT(V, comp, dim=24, layers=2, heads=2, r=4)
        prod.net.set_lora_weights(ts=0.3, keep=0.7, fail=0.6)
        prod.net.freeze_for_generation()
        prod.net.eval()

        never = np.array([t.startswith("<") or t == "bad anatomy" for t in vocab], dtype=bool)
        never[prod._eos_id] = False
        her_m = np.array([t in ("aqua hair", "blue eyes", "bad anatomy", "glasses") for t in vocab], dtype=bool)
        outside = np.array([t == "poking another's breast" for t in vocab], dtype=bool)
        outside_other = outside.copy()
        cum = np.array([t == "cum in pussy" for t in vocab], dtype=bool)
        prod.never_mask = never
        prod.her_mask = her_m
        prod.outside_mask = outside
        prod.outside_other = outside_other
        prod.cum_mask = cum
        prod._never_t = torch.from_numpy(never)
        prod._her_t = torch.from_numpy(her_m)
        prod._outside_t = torch.from_numpy(outside)
        prod._outside_f = prod._outside_t.float()
        prod._outside_other_t = torch.from_numpy(outside_other)
        prod._cum_t = torch.from_numpy(cum)
        prod.step_tables = {
            "has_cid": np.zeros(V, dtype=bool),
            "toxic_adj_target": {},
            "dim": 4,
            "w_tr": torch.zeros((2, V)),
            "w_kp": torch.zeros((2, V)),
        }
        prod.by_cast = {
            "solo": [{"cast": "solo", "rating": "nsfw", "stage": 1, "tags": ["aqua hair", "smile", "outdoors"], "steps": [0, 2, 5]}],
            "pair": [],
        }
        prod._pool_cache = {}

        captured_masks = []
        orig_prefill = prod.net.prefill_kv

        def spy_prefill(x0, pos0, valid_mask):
            return orig_prefill(x0, pos0, valid_mask)

        # Spy on masked_fill via torch.Tensor.masked_fill or inspect _step by capturing first step mask
        orig_topk = torch.topk

        def spy_topk(tensor, k, dim=-1):
            if tensor.shape[-1] == V and not captured_masks:
                captured_masks.append(torch.isinf(tensor[0]).clone())
            return orig_topk(tensor, k, dim=dim)

        must_ids = [ix["bad anatomy"], ix["cum in pussy"], ix["poking another's breast"], ix["glasses"], ix["blue eyes"]]
        ban_ids = [ix["glasses"]]
        spec = ("solo", ["glasses"], {"glasses"}, ban_ids, must_ids, ["hatsune miku"])
        with mock.patch.object(torch, "topk", side_effect=spy_topk):
            prod._generate_drafts_batch([spec], n_cand=1)

        self.assertTrue(captured_masks, "expected step decoding to invoke topk")
        m = captured_masks[0]
        # Hard masks must NEVER be unmasked by must_ids when character lock is active
        self.assertTrue(bool(m[ix["bad anatomy"]]), "_never_t was unmasked")
        self.assertTrue(bool(m[ix["cum in pussy"]]), "_cum_t (stage < 2) was unmasked")
        self.assertTrue(bool(m[ix["poking another's breast"]]), "_outside_other_t (solo) was unmasked")
        self.assertTrue(bool(m[ix["glasses"]]), "ban_ids was unmasked")
        self.assertTrue(bool(m[ix["hatsune miku"]]), "chosen_ids was unmasked")
        # Meanwhile blue eyes (only in _her_t, not in never/ban/cum/solo_other/chosen) IS unmasked
        self.assertFalse(bool(m[ix["blue eyes"]]), "pure _her_t tag in must should be unmasked")

    def _build_synthetic_producer(self):
        vocab = SPECIAL + GIVEN + [
            "hatsune miku", "aqua hair", "blue eyes", "smile",
            "bad anatomy", "cum in pussy", "poking another's breast", "glasses", "outdoors",
        ]
        ix = {t: i for i, t in enumerate(vocab)}
        V = len(vocab)
        comp = {
            "n_heads": 4, "n_mods": 2, "n_facets": 4,
            "head_ids": [i % 4 for i in range(V)],
            "mod1_ids": [0] * V,
            "mod2_ids": [0] * V,
            "facet_ids": [i % 4 for i in range(V)],
        }
        torch.manual_seed(9)
        prod = MultiLoRAArmProducer.__new__(MultiLoRAArmProducer)
        prod.rng = random.Random(11)
        prod.dev = "cpu"
        prod.vocab = vocab
        prod.vocab_set = set(vocab)
        prod.ix = ix
        prod._eos_id = ix["<eos>"]
        prod._pad_id = ix["<pad>"]
        prod.w_ts, prod.w_keep, prod.w_fail, prod.w_ml_step, prod.novel_bonus = 0.3, 0.7, 0.6, 0.0, 0.0
        prod.policy = default_policy()
        prod.policy["exploit"]["w_ml_step"] = 0.0
        prod.policy["exploit"]["novel_bonus"] = 0.0
        prod.use_ml_selector = False
        prod.qwen_reranker = None
        prod.leg_risk = SimpleNamespace(score=lambda T: {"fail": 0.0, "trash": 0.0})
        prod.leg_pair_risk = prod.leg_risk
        prod.near = Near([])
        prod.recent_her = collections.deque(maxlen=25)
        prod.recent_scenes = collections.deque(maxlen=40)
        prod._frozen_cache = {}
        prod.short = []
        prod.last_meta = {}
        prod.net = MultiLoRAGPT(V, comp, dim=24, layers=2, heads=2, r=4)
        prod.net.set_lora_weights(ts=0.3, keep=0.7, fail=0.6)
        prod.net.freeze_for_generation()
        prod.net.eval()

        never = np.array([t.startswith("<") or t == "bad anatomy" for t in vocab], dtype=bool)
        never[prod._eos_id] = False
        her_m = np.array([t in ("aqua hair", "blue eyes", "bad anatomy", "glasses") for t in vocab], dtype=bool)
        outside = np.array([t == "poking another's breast" for t in vocab], dtype=bool)
        outside_other = outside.copy()
        cum = np.array([t == "cum in pussy" for t in vocab], dtype=bool)
        prod.never_mask = never
        prod.her_mask = her_m
        prod.outside_mask = outside
        prod.outside_other = outside_other
        prod.cum_mask = cum
        prod._never_t = torch.from_numpy(never)
        prod._her_t = torch.from_numpy(her_m)
        prod._outside_t = torch.from_numpy(outside)
        prod._outside_f = prod._outside_t.float()
        prod._outside_other_t = torch.from_numpy(outside_other)
        prod._cum_t = torch.from_numpy(cum)
        prod.step_tables = {
            "has_cid": np.zeros(V, dtype=bool),
            "toxic_adj_target": {},
            "dim": 4,
            "w_tr": torch.zeros((2, V)),
            "w_kp": torch.zeros((2, V)),
        }
        prod.by_cast = {
            "solo": [{"cast": "solo", "rating": "nsfw", "stage": 1, "tags": ["aqua hair", "smile", "outdoors"], "steps": [0, 2, 5]}],
            "pair": [],
        }
        prod._pool_cache = {}
        return prod

    def test_produce_batch_must_respects_ban_never_cum_and_solo_other(self):
        prod = self._build_synthetic_producer()
        must = [
            "blue eyes",
            "glasses",
            "bad anatomy",
            "cum in pussy",
            "poking another's breast",
            "my_custom_tag",
            "my_banned_unknown",
        ]
        ban = ["glasses", "my_banned_unknown"]
        res = list(prod.produce_batch(
            ["solo"],
            must=must,
            ban=ban,
            character=["hatsune miku"],
            n_cand=1,
            anti_near=False,
        ))
        self.assertEqual(len(res), 1)
        T, _, short = res[0]
        s = set(T)
        self.assertIn("hatsune miku", s)
        self.assertIn("blue eyes", s)
        self.assertIn("my_custom_tag", s)
        for blocked in ("glasses", "my_banned_unknown", "bad anatomy", "cum in pussy", "poking another's breast"):
            self.assertNotIn(blocked, s, f"{blocked!r} leaked into produce_batch output: {T}")
            self.assertIn(blocked, short)

        # Template step-0 her_tags must also respect ban_set when character lock is absent
        res2 = list(prod.produce_batch(["solo"], ban=["aqua hair"], n_cand=1, anti_near=False))
        T2, _, _ = res2[0]
        self.assertNotIn("aqua hair", set(T2))

    def test_gen_write_must_respects_ban_never_cum_and_solo_other(self):
        vocab = SPECIAL + GIVEN + [
            "hatsune miku", "aqua hair", "blue eyes", "smile",
            "bad anatomy", "cum in pussy", "poking another's breast", "glasses", "outdoors",
        ]
        ix = {t: i for i, t in enumerate(vocab)}
        g = Gen.__new__(Gen)
        g.torch = torch
        g.rng = random.Random(7)
        g.temp = 1.0
        g.top_p = 0.95
        g.novel = 0.0
        g.novel_max = 2
        g.algo = "base"
        g.recent_tags = collections.deque(maxlen=24)
        g.dev = "cpu"
        g.vocab = vocab
        g.ix = ix
        g.named = np.array([t == "hatsune miku" for t in vocab], dtype=bool)
        g.never = np.array([t.startswith("<") or t in ("hatsune miku", "bad anatomy") for t in vocab], dtype=bool)
        g.never[ix["<eos>"]] = False
        g.cum = np.array([t == "cum in pussy" for t in vocab], dtype=bool)
        g.outside = np.array([t == "poking another's breast" for t in vocab], dtype=bool)
        g.outside_other = g.outside.copy()
        g.disliked = lambda t: False
        g._is_defect = lambda t: t == "bad anatomy"
        g.cards = None
        g.step = {("nsfw", t): (0 if t == "hatsune miku" else 2) for t in vocab}

        class TinyNet:
            def __call__(self, x):
                lg = torch.full((1, x.shape[1], len(vocab)), -5.0)
                lg[0, -1, ix["<eos>"]] = 10.0
                return lg

        g.net = TinyNet()
        plan = {"cast": "solo", "rating": "nsfw", "stage": 1, "length": 8, "her": ["aqua hair"], "card": None}
        out = g.write(
            plan,
            must=["hatsune miku", "blue eyes", "glasses", "bad anatomy", "cum in pussy", "poking another's breast", "my_custom_tag", "my_banned_unknown"],
            ban=["aqua hair", "glasses", "my_banned_unknown"],
        )
        s = set(out)
        self.assertIn("hatsune miku", s)
        self.assertIn("blue eyes", s)
        self.assertIn("my_custom_tag", s)
        for blocked in ("aqua hair", "glasses", "my_banned_unknown", "bad anatomy", "cum in pussy", "poking another's breast"):
            self.assertNotIn(blocked, s, f"{blocked!r} leaked into Gen.write output: {out}")
            if blocked != "aqua hair":
                self.assertIn(blocked, g.last["missing"])


class TestLoraRetrainRollbackAndFD1(unittest.TestCase):
    def test_rollback_deletes_newer_only_files_and_recovers_on_failure(self):
        with tempfile.TemporaryDirectory() as tmp:
            suite_dir = os.path.join(tmp, "suite")
            snap_dir = os.path.join(suite_dir, "prev_20261104_0958")
            kb_dir = os.path.join(tmp, "kb")
            critic_path = os.path.join(kb_dir, "failure_ml.pt")
            reranker_path = os.path.join(kb_dir, "qwen_reranker.pt")
            os.makedirs(snap_dir)
            os.makedirs(kb_dir)

            # Active suite has newer artifacts absent from old snapshot
            for fname, val in (
                ("best.pt", "new_best"),
                ("corpus.json", '{"v":2}'),
                ("lora_ts.pt", "new_ts"),
                ("lora_keep.pt", "new_keep"),
                ("lora_fail.pt", "new_fail"),
                ("policy.json", '{"exploit":{"w_ts":0.4}}'),
            ):
                with open(os.path.join(suite_dir, fname), "w", encoding="utf-8") as f:
                    f.write(val)
            with open(critic_path, "w", encoding="utf-8") as f:
                f.write("new_critic")
            with open(reranker_path, "w", encoding="utf-8") as f:
                f.write("new_reranker")

            for fname, val in (
                ("best.pt", "old_best"),
                ("corpus.json", '{"v":1}'),
                ("lora_ts.pt", "old_ts"),
                ("lora_keep.pt", "old_keep"),
            ):
                with open(os.path.join(snap_dir, fname), "w", encoding="utf-8") as f:
                    f.write(val)

            # Simulate mid-swap failure and verify full recovery from backup_dir
            real_replace = os.replace
            calls = [0]

            def failing_replace(src, dst):
                calls[0] += 1
                if calls[0] == 2:
                    raise OSError("simulated disk error")
                return real_replace(src, dst)

            with mock.patch("v3.lora_retrain.os.replace", side_effect=failing_replace):
                with self.assertRaises(OSError):
                    lora_retrain.rollback_snapshot(
                        "prev_20261104_0958",
                        suite_dir=suite_dir,
                        critic_path=critic_path,
                        reranker_path=reranker_path,
                    )
            with open(os.path.join(suite_dir, "best.pt"), encoding="utf-8") as f:
                self.assertEqual(f.read(), "new_best")

            # Clean rollback deletes newer-only files absent from snap_dir
            res = lora_retrain.rollback_snapshot(
                "prev_20261104_0958",
                suite_dir=suite_dir,
                critic_path=critic_path,
                reranker_path=reranker_path,
            )
            self.assertEqual(res["status"], "rolled_back")
            with open(os.path.join(suite_dir, "best.pt"), encoding="utf-8") as f:
                self.assertEqual(f.read(), "old_best")
            self.assertFalse(os.path.exists(os.path.join(suite_dir, "policy.json")))
            self.assertFalse(os.path.exists(os.path.join(suite_dir, "lora_fail.pt")))
            self.assertFalse(os.path.exists(critic_path))
            self.assertFalse(os.path.exists(reranker_path))

        # Legacy preference-lab.exe helper removed in favor of direct ComfyView DB + image metadata
        self.assertFalse(hasattr(lora_retrain, "LABS"))
        self.assertFalse(hasattr(lora_retrain, "lab"))

    def test_fd1_isolation_keeps_stdout_json_clean(self):
        tools_dir = os.path.dirname(os.path.dirname(os.path.abspath(__file__)))
        script = (
            "import json, os, subprocess, sys\n"
            "from v3.lora_retrain import isolate_stdout_for_json\n"
            "with isolate_stdout_for_json(True) as out:\n"
            "    print('PY_NOISE_ON_STDOUT')\n"
            "    os.write(1, b'NATIVE_FD1_NOISE\\n')\n"
            "    subprocess.run([sys.executable, '-c', \"print('CHILD_STDOUT_NOISE')\"], check=True)\n"
            "    out.write(json.dumps({'clean': True}) + '\\n')\n"
        )
        proc = subprocess.run(
            [sys.executable, "-X", "utf8", "-c", script],
            cwd=tools_dir,
            capture_output=True,
            text=True,
            check=True,
        )
        lines = [ln for ln in proc.stdout.splitlines() if ln.strip()]
        self.assertEqual(len(lines), 1, f"expected exactly 1 JSON line on stdout, got: {proc.stdout!r}")
        self.assertEqual(json.loads(lines[0]), {"clean": True})
        self.assertIn("PY_NOISE_ON_STDOUT", proc.stderr)
        self.assertIn("NATIVE_FD1_NOISE", proc.stderr)
        self.assertIn("CHILD_STDOUT_NOISE", proc.stderr)


class TestMlWorkerJsonRpc(unittest.TestCase):
    def test_subprocess_jsonrpc_and_fd1_isolation(self):
        tools_dir = os.path.dirname(os.path.dirname(os.path.abspath(__file__)))
        # Run ml_worker via inline launcher that injects C-level FD 1 noise before serving stdio
        launcher = (
            "import os, sys; "
            "from v3 import ml_worker; "
            "proto = ml_worker.ProtoIO.from_isolated_stdio(); "
            "print('PYTHON_PRINT_NOISE'); "
            "os.write(1, b'C_FD1_NOISE\\n'); "
            "srv = ml_worker.MLWorkerServer(proto, idle_unload_secs=0.5); "
            "srv.serve(sys.stdin); "
            "proto.close()"
        )
        proc = subprocess.Popen(
            [sys.executable, "-X", "utf8", "-u", "-W", "ignore", "-c", launcher],
            cwd=tools_dir,
            stdin=subprocess.PIPE,
            stdout=subprocess.PIPE,
            stderr=subprocess.PIPE,
            text=True,
            encoding="utf-8",
        )
        try:
            reqs = [
                "{bad json",
                json.dumps({"jsonrpc": "1.0", "id": 1, "method": "ping"}),
                json.dumps({"jsonrpc": "2.0", "id": 2, "method": "ping"}),
                json.dumps({"jsonrpc": "2.0", "id": 3, "method": "status"}),
                json.dumps({"jsonrpc": "2.0", "id": 4, "method": "no_such_method"}),
                json.dumps({"jsonrpc": "2.0", "id": 5, "method": "lora_produce", "params": "not-a-dict"}),
                json.dumps({"jsonrpc": "2.0", "id": 6, "method": "unload_vram"}),
                json.dumps({"jsonrpc": "2.0", "id": 7, "method": "shutdown"}),
            ]
            out, err = proc.communicate("\n".join(reqs) + "\n", timeout=90)
            self.assertEqual(proc.returncode, 0, f"stderr={err}")
            parsed = [json.loads(ln) for ln in out.splitlines() if ln.strip()]
            self.assertEqual(len(parsed), len(reqs), f"stdout={out!r}")
            self.assertEqual(parsed[0]["error"]["code"], ml_worker.JSONRPC_PARSE_ERROR)
            self.assertEqual(parsed[1]["error"]["code"], ml_worker.JSONRPC_INVALID_REQUEST)
            self.assertTrue(parsed[2]["result"]["ok"])
            self.assertIsInstance(parsed[2]["result"]["pid"], int)
            self.assertGreater(parsed[2]["result"]["pid"], 0)
            self.assertTrue(parsed[3]["result"]["ok"])
            self.assertFalse(parsed[3]["result"]["busy"])
            self.assertIn("cuda", parsed[3]["result"])
            self.assertEqual(parsed[4]["error"]["code"], ml_worker.JSONRPC_METHOD_NOT_FOUND)
            self.assertEqual(parsed[5]["error"]["code"], ml_worker.JSONRPC_INVALID_PARAMS)
            self.assertTrue(parsed[6]["result"]["unloaded"])
            self.assertTrue(parsed[7]["result"]["shutdown"])
            self.assertIn("PYTHON_PRINT_NOISE", err)
            self.assertIn("C_FD1_NOISE", err)
        finally:
            if proc.poll() is None:
                proc.kill()
                proc.wait(timeout=5)

    def test_idle_unload_secs_watchdog_unloads_cached_models(self):
        class DummyModel:
            def __init__(self):
                self.closed = False

            def close(self):
                self.closed = True

        mgr = ml_worker.ModelManager(idle_unload_secs=0.2)
        dummy = DummyModel()
        mgr._lora_producer = dummy
        mgr._lora_label = "DummyProducer(cpu)"
        mgr._refresh_labels_locked()
        mgr._last_activity = time.monotonic()
        mgr.start_watchdog()
        try:
            deadline = time.monotonic() + 2.5
            while time.monotonic() < deadline and not dummy.closed:
                time.sleep(0.05)
            self.assertTrue(dummy.closed, "expected idle watchdog to call close() on cached model")
            self.assertEqual(mgr.status()["loaded"], [])
        finally:
            mgr.stop_watchdog()


class TestAuditRegressionFixes(unittest.TestCase):
    def test_isolated_kb_paths_and_train_run_never_target_repo_kb(self):
        repo_kb = os.path.normcase(os.path.abspath(os.path.join(HERE, "kb")))
        with tempfile.TemporaryDirectory() as tmp:
            data_dir = os.path.join(tmp, "v3_data")
            os.makedirs(data_dir, exist_ok=True)
            with mock.patch.dict(os.environ, {"COMFYVIEW_V3_DATA": data_dir}, clear=False):
                for k in ("COMFYVIEW_V3_KB", "COMFYVIEW_FAILURE_ML_PATH", "COMFYVIEW_RERANKER_PATH"):
                    os.environ.pop(k, None)
                c_p, r_p = lora_retrain._default_kb_paths()
                self.assertEqual(os.path.normcase(os.path.abspath(c_p)),
                                 os.path.normcase(os.path.abspath(os.path.join(data_dir, "kb", "failure_ml.pt"))))
                self.assertEqual(os.path.normcase(os.path.abspath(r_p)),
                                 os.path.normcase(os.path.abspath(os.path.join(data_dir, "kb", "qwen_reranker.pt"))))

                # Independent resolution when only COMFYVIEW_FAILURE_ML_PATH is set
                custom_c = os.path.join(tmp, "custom_c.pt")
                with mock.patch.dict(os.environ, {"COMFYVIEW_FAILURE_ML_PATH": custom_c}, clear=False):
                    c2, r2 = lora_retrain._default_kb_paths()
                    self.assertEqual(os.path.normcase(os.path.abspath(c2)), os.path.normcase(os.path.abspath(custom_c)))
                    self.assertEqual(os.path.normcase(os.path.abspath(r2)),
                                     os.path.normcase(os.path.abspath(os.path.join(data_dir, "kb", "qwen_reranker.pt"))))

                # rollback_snapshot without explicit paths uses _default_kb_paths()
                suite_dir = os.path.join(tmp, "suite")
                snap_dir = os.path.join(suite_dir, "prev_20261129_190000")
                os.makedirs(snap_dir, exist_ok=True)
                for fn, txt in (("best.pt", "old_b"), ("corpus.json", "{}"), ("failure_ml.pt", "old_c"), ("qwen_reranker.pt", "old_r")):
                    with open(os.path.join(snap_dir, fn), "w", encoding="utf-8") as f:
                        f.write(txt)
                lora_retrain.rollback_snapshot("prev_20261129_190000", suite_dir=suite_dir)
                self.assertTrue(os.path.exists(c_p))
                self.assertTrue(os.path.exists(r_p))

                # failure_ml.fit_all without out_path writes to isolated <DATA>/kb/failure_ml.pt
                fake_rows = [
                    {"round": "r1", "slot": i, "cast": "solo", "tags": ["smile", "dress", "outdoors"],
                     "all": ["1girl", "solo", "smile", "dress", "outdoors"], "fail": 0, "trash": i % 2, "keep": 1 - (i % 2)}
                    for i in range(6)
                ]
                fake_net = failure_ml.InteractionCriticNet(
                    4,
                    {"n_heads": 2, "n_mods": 1, "n_facets": 2, "head_ids": [0, 1, 0, 1],
                     "mod1_ids": [0] * 4, "mod2_ids": [0] * 4, "facet_ids": [0, 1, 0, 1]},
                )
                saved_targets = []
                with mock.patch.object(failure_ml, "load_all_datasets", return_value=fake_rows), \
                     mock.patch.object(failure_ml, "train_critic", return_value=(fake_net, {"n_heads": 2, "n_mods": 1, "n_facets": 2, "head_ids": [0, 1, 0, 1], "mod1_ids": [0] * 4, "mod2_ids": [0] * 4, "facet_ids": [0, 1, 0, 1]})), \
                     mock.patch.object(failure_ml, "_save_critic_checkpoint", side_effect=lambda *a, **kw: saved_targets.append(a[5])):
                    failure_ml.fit_all()
                self.assertEqual(len(saved_targets), 1)
                self.assertEqual(os.path.normcase(os.path.abspath(saved_targets[0])), os.path.normcase(os.path.abspath(c_p)))
                self.assertNotEqual(os.path.normcase(os.path.dirname(os.path.abspath(saved_targets[0]))), repo_kb)

        # Subprocess verification of lora_retrain.train_run() with overridden APPDATA (never repo kb)
        with tempfile.TemporaryDirectory() as tmp:
            appdata = os.path.join(tmp, "roaming")
            v3_data = os.path.join(appdata, "com.kill9.comfyview", "preference-lab", "v3")
            suite_dir = os.path.join(v3_data, "lm_lora_suite")
            qwen_dir = os.path.join(tmp, "qwen_tok")
            qwen_wt = os.path.join(tmp, "qwen.safetensors")
            os.makedirs(suite_dir, exist_ok=True)
            os.makedirs(qwen_dir, exist_ok=True)
            with open(qwen_wt, "wb") as f:
                f.write(b"fake")

            vocab = SPECIAL + GIVEN + ["smile", "outdoors", "dress", "blush"]
            comp = {"n_heads": 4, "n_mods": 1, "n_facets": 4, "head_ids": [i % 4 for i in range(len(vocab))],
                    "mod1_ids": [0] * len(vocab), "mod2_ids": [0] * len(vocab), "facet_ids": [i % 4 for i in range(len(vocab))]}
            corpus_line = {"split": "keep", "cast": "solo", "rating": "sfw", "stage": None,
                           "tags": ["smile", "outdoors", "dress", "blush"], "steps": [2, 5, 4, 2], "origin": "test"}
            with open(os.path.join(suite_dir, "corpus.json"), "w", encoding="utf-8") as f:
                json.dump({"vocab": vocab, "comp_meta": comp, "corpus": [corpus_line] * 4}, f)
            net = MultiLoRAGPT(len(vocab), comp)
            torch.save({"model": net.state_dict()}, os.path.join(suite_dir, "best.pt"))

            env = os.environ.copy()
            env["APPDATA"] = appdata
            for k in ("COMFYVIEW_V3_DATA", "COMFYVIEW_V3_DB", "COMFYVIEW_V3_KB", "COMFYVIEW_FAILURE_ML_PATH", "COMFYVIEW_RERANKER_PATH"):
                env.pop(k, None)
            env["COMFYVIEW_QWEN3_TOKENIZER"] = qwen_dir
            env["COMFYVIEW_QWEN3_WEIGHTS"] = qwen_wt

            probe = (
                "import json, os, torch\n"
                "from unittest import mock\n"
                "from v3 import failure_ml, lora_retrain, qwen_reranker\n"
                "captured = {}\n"
                "def fake_critic(staged, extra_rows=None, current_model_path=None, device='cpu', user_only=False):\n"
                "    captured['critic_staged'] = staged\n"
                "    captured['critic_current'] = current_model_path\n"
                "    torch.save({'ok': True}, staged)\n"
                "    return {'old_trash_auc': 0.8, 'new_trash_auc': 0.85, 'old_keep_auc': 0.7, 'new_keep_auc': 0.75}\n"
                "_dev = 'cuda' if torch.cuda.is_available() else 'cpu'\n"
                "def fake_qwen(staged, extra_rows=None, current_path=None, device=_dev, user_only=False):\n"
                "    captured['qwen_staged'] = staged\n"
                "    captured['qwen_current'] = current_path\n"
                "    torch.save({'ok': True}, staged)\n"
                "    return {'old_keep_auc': 0.8, 'new_keep_auc': 0.85, 'new_encoded': 0}\n"
                "corpus_line = {'split': 'keep', 'cast': 'solo', 'rating': 'sfw', 'stage': None,\n"
                "               'tags': ['smile', 'outdoors', 'dress', 'blush'], 'steps': [2, 5, 4, 2], 'origin': 'test'}\n"
                "with mock.patch.object(lora_retrain, '_resolve_device_with_fallback', return_value=(_dev, 'unreachable', None)), \\\n"
                "     mock.patch.object(lora_retrain, 'discover_folders', return_value=[]), \\\n"
                "     mock.patch.object(lora_retrain, 'read_comfyview_prompts', return_value={}), \\\n"
                "     mock.patch.object(lora_retrain, '_scan_folder_verdicts', return_value=[]), \\\n"
                "     mock.patch.object(lora_retrain, 'build', return_value=([corpus_line] * 6, {}, {}, [])), \\\n"
                "     mock.patch.object(lora_retrain, 'report', return_value={}), \\\n"
                "     mock.patch.object(lora_retrain, 'train_lora', side_effect=lambda net, *a, **kw: ({k: v.clone() for k, v in net.loras[a[0]].state_dict().items()}, 1.0)), \\\n"
                "     mock.patch.object(lora_retrain, 'train_lora_dpo', return_value=({}, {'skipped': True})), \\\n"
                "     mock.patch.object(lora_retrain, 'verify_staged', return_value=(True, [], {'base_sim': {}, 'staged_sim': {}})), \\\n"
                "     mock.patch.object(failure_ml, 'fit_critic_staged', side_effect=fake_critic), \\\n"
                "     mock.patch.object(qwen_reranker, 'fit_qwen_reranker_staged', side_effect=fake_qwen):\n"
                "    res = lora_retrain.train_run(device=_dev, only='keep', skip_dpo=True, fresh=True, min_critic_keep=0, min_critic_trash=0, min_critic_total=0)\n"
                "print(json.dumps({'captured': captured, 'status': res['status'], 'dev': _dev}))\n"
            )
            proc = subprocess.run(
                [sys.executable, "-X", "utf8", "-c", probe],
                cwd=TOOLS,
                env=env,
                capture_output=True,
                text=True,
            )
            self.assertEqual(proc.returncode, 0, f"stdout={proc.stdout}\nstderr={proc.stderr}")
            out = json.loads(proc.stdout.strip().splitlines()[-1])
            self.assertEqual(out["status"], "promoted")
            expected_c = os.path.normcase(os.path.abspath(os.path.join(v3_data, "kb", "failure_ml.pt")))
            expected_r = os.path.normcase(os.path.abspath(os.path.join(v3_data, "kb", "qwen_reranker.pt")))
            self.assertTrue(os.path.exists(expected_c))
            if out["dev"] == "cuda":
                self.assertTrue(os.path.exists(expected_r))
            else:
                self.assertNotIn("qwen_staged", out["captured"])

    def test_same_second_rollback_backup_disambiguation(self):
        with tempfile.TemporaryDirectory() as tmp:
            suite_dir = os.path.join(tmp, "suite")
            snap_dir = os.path.join(suite_dir, "prev_20261129_120000")
            kb_dir = os.path.join(tmp, "kb")
            critic_path = os.path.join(kb_dir, "failure_ml.pt")
            reranker_path = os.path.join(kb_dir, "qwen_reranker.pt")
            os.makedirs(snap_dir, exist_ok=True)
            os.makedirs(kb_dir, exist_ok=True)
            for fn in ("best.pt", "corpus.json"):
                with open(os.path.join(snap_dir, fn), "w", encoding="utf-8") as f:
                    f.write("old")
                with open(os.path.join(suite_dir, fn), "w", encoding="utf-8") as f:
                    f.write("new")
            with open(os.path.join(suite_dir, "policy.json"), "w", encoding="utf-8") as f:
                f.write("{}")

            fixed_now = lora_retrain.datetime.datetime(2026, 11, 29, 12, 34, 56, 789000)

            class FixedDateTime(lora_retrain.datetime.datetime):
                @classmethod
                def now(cls, tz=None):
                    return fixed_now

            with mock.patch.object(lora_retrain.datetime, "datetime", FixedDateTime):
                r1 = lora_retrain.rollback_snapshot("prev_20261129_120000", suite_dir=suite_dir,
                                                    critic_path=critic_path, reranker_path=reranker_path)
                r2 = lora_retrain.rollback_snapshot("prev_20261129_120000", suite_dir=suite_dir,
                                                    critic_path=critic_path, reranker_path=reranker_path)

            self.assertNotEqual(r1["backup"], r2["backup"])
            self.assertTrue(os.path.exists(os.path.join(suite_dir, r1["backup"], "policy.json")))
            self.assertFalse(os.path.exists(os.path.join(suite_dir, r2["backup"], "policy.json")))

    def test_qwen2_fast_tokenizer_builds_without_transformers(self):
        with tempfile.TemporaryDirectory() as tmp:
            tok_dir = os.path.join(tmp, "tok")
            os.makedirs(tok_dir, exist_ok=True)
            vocab = {"<|endoftext|>": 0, "a": 1, "b": 2, "ab": 3}
            with open(os.path.join(tok_dir, "vocab.json"), "w", encoding="utf-8") as f:
                json.dump(vocab, f)
            with open(os.path.join(tok_dir, "merges.txt"), "w", encoding="utf-8") as f:
                f.write("#version: 0.2\na b\n")
            with open(os.path.join(tok_dir, "tokenizer_config.json"), "w", encoding="utf-8") as f:
                json.dump({"added_tokens_decoder": {"0": {"content": "<|endoftext|>", "special": True}}}, f)

            out_json = os.path.join(tmp, "nested", "qwen25_tokenizer.json")
            probe = (
                "import sys\n"
                "from unittest import mock\n"
                "from v3 import qwen_reranker\n"
                f"tok_dir = {tok_dir!r}\n"
                f"out_json = {out_json!r}\n"
                "with mock.patch.object(qwen_reranker, 'QWEN_TOKENIZER', tok_dir), \\\n"
                "     mock.patch.object(qwen_reranker, 'FAST_TOKENIZER_PATH', out_json):\n"
                "    w = qwen_reranker._load_fast_tokenizer()\n"
                "    enc = w(['ab', 'a'], max_length=8)\n"
                "assert 'transformers' not in sys.modules, 'transformers must not be imported'\n"
                "assert enc['input_ids'].shape[0] == 2\n"
                "assert enc['input_ids'].tolist()[0][0] == 3\n"
            )
            subprocess.run([sys.executable, "-X", "utf8", "-c", probe], cwd=TOOLS, check=True)
            self.assertTrue(os.path.exists(out_json))

        if os.path.isdir(qwen_reranker.QWEN_TOKENIZER):
            with tempfile.TemporaryDirectory() as tmp:
                out_real = os.path.join(tmp, "qwen25_tokenizer.json")
                probe_real = (
                    "import sys\n"
                    "from unittest import mock\n"
                    "from v3 import qwen_reranker\n"
                    f"out_real = {out_real!r}\n"
                    "with mock.patch.object(qwen_reranker, 'FAST_TOKENIZER_PATH', out_real):\n"
                    "    w = qwen_reranker._load_fast_tokenizer()\n"
                    "    enc = w(['1girl, solo, smile', '1boy, 1girl, hetero, <lora:x:1>'], max_length=16)\n"
                    "assert 'transformers' not in sys.modules\n"
                    "assert enc['input_ids'].shape[0] == 2\n"
                    "assert w._tok.token_to_id('<|endoftext|>') == 151643\n"
                )
                subprocess.run([sys.executable, "-X", "utf8", "-c", probe_real], cwd=TOOLS, check=True)
                self.assertTrue(os.path.exists(out_real))

    def test_ml_worker_invalid_params_return_minus_32602(self):
        lines = []

        class CaptureIO:
            def send_result(self, req_id, result):
                lines.append({"id": req_id, "result": result})

            def send_error(self, req_id, code, message, data=None):
                lines.append({"id": req_id, "error": {"code": code, "message": message}})

            def send_progress(self, req_id, pct, stage):
                pass

        srv = ml_worker.MLWorkerServer(CaptureIO(), idle_unload_secs=0.0)
        try:
            bad_calls = [
                ("lora_produce", {"explore": "abc"}),
                ("lora_produce", {"explore": float("nan")}),
                ("lora_produce", {"seed": "bad"}),
                ("lora_produce", {"seed": True}),
                ("lora_produce", {"n": 0}),
                ("lora_produce", {"n": True}),
                ("lora_produce", {"chunk_size": 0}),
                ("lora_produce", {"boost": {"smile": "bad"}}),
                ("lora_produce", {"gen": "base", "temp": "bad"}),
                ("lora_produce", {"gen": "base", "temp": 0}),
                ("lora_retrain", {"action": "train", "only": "bad_split"}),
                ("lora_retrain", {"action": "train", "device": "tpu"}),
                ("lora_retrain", {"action": "rollback", "snapshot": "../escape"}),
                ("qwen_reranker", {"action": "score", "prompts": ["a"], "batch_size": 0}),
                ("qwen_reranker", {"action": "fit", "epochs": 0}),
                ("qwen_reranker", {"action": "fit", "epochs": True}),
                ("gen", {"n": 0}),
                ("gen", {"seed": "abc"}),
            ]
            for idx, (meth, prm) in enumerate(bad_calls, 1):
                srv.handle_line(json.dumps({"jsonrpc": "2.0", "id": idx, "method": meth, "params": prm}))
            srv._wait_in_flight()
            self.assertEqual(len(lines), len(bad_calls))
            for item, (meth, prm) in zip(lines, bad_calls):
                self.assertIn("error", item, f"expected -32602 for {meth}({prm}), got {item}")
                self.assertEqual(item["error"]["code"], ml_worker.JSONRPC_INVALID_PARAMS, f"bad code for {meth}({prm}): {item}")
        finally:
            srv.executor.shutdown(wait=True)

    def test_loop_import_without_appdata_and_env_overrides(self):
        with tempfile.TemporaryDirectory() as tmp:
            env = os.environ.copy()
            env.pop("APPDATA", None)
            env["COMFYVIEW_COMFY_OUTPUT"] = tmp
            probe = (
                "import json\n"
                "from v3 import loop, pixai_eval\n"
                "print(json.dumps({'folders': loop.FOLDERS, 'shared': [s[0] for s in loop.SHARED], 'req': loop.REQUESTS}))\n"
            )
            proc = subprocess.run([sys.executable, "-X", "utf8", "-c", probe], cwd=TOOLS, env=env,
                                  capture_output=True, text=True, check=True)
            data = json.loads(proc.stdout.strip())
            self.assertTrue(all(os.path.abspath(p).startswith(os.path.abspath(tmp)) for p in data["folders"]))
            self.assertTrue(all(os.path.abspath(p).startswith(os.path.abspath(tmp)) for p in data["shared"]))
            self.assertTrue(bool(data["req"]))

    def test_runtime_kb_env_overrides_after_module_import(self):
        repo_kb = os.path.normcase(os.path.abspath(os.path.join(HERE, "kb")))
        with tempfile.TemporaryDirectory() as tmp:
            custom_c = os.path.join(tmp, "runtime_custom_failure_ml.pt")
            custom_r = os.path.join(tmp, "runtime_custom_qwen_reranker.pt")
            custom_kb = os.path.join(tmp, "runtime_kb_dir")
            os.makedirs(custom_kb, exist_ok=True)

            fake_rows = [
                {"round": "r9", "slot": i, "cast": "solo", "tags": ["smile", "dress", "outdoors"],
                 "all": ["1girl", "solo", "smile", "dress", "outdoors"], "fail": 0, "trash": i % 2, "keep": 1 - (i % 2)}
                for i in range(6)
            ]
            fake_comp = {
                "n_heads": 2, "n_mods": 1, "n_facets": 2,
                "head_ids": [0, 1, 0, 1], "mod1_ids": [0] * 4, "mod2_ids": [0] * 4, "facet_ids": [0, 1, 0, 1],
            }
            fake_net = failure_ml.InteractionCriticNet(4, fake_comp)
            fake_cache = {
                sha1(", ".join(r["all"])): np.zeros(1024, dtype=np.float16)
                for r in fake_rows
            }

            with mock.patch.dict(os.environ, {}, clear=False):
                for k in ("COMFYVIEW_V3_KB", "COMFYVIEW_FAILURE_ML_PATH", "COMFYVIEW_RERANKER_PATH"):
                    os.environ.pop(k, None)

                # Set explicit file overrides AFTER v3.failure_ml / v3.qwen_reranker were already imported
                os.environ["COMFYVIEW_FAILURE_ML_PATH"] = custom_c
                os.environ["COMFYVIEW_RERANKER_PATH"] = custom_r

                c_def, r_def = store.default_kb_paths()
                self.assertEqual(os.path.normcase(os.path.abspath(c_def)), os.path.normcase(os.path.abspath(custom_c)))
                self.assertEqual(os.path.normcase(os.path.abspath(r_def)), os.path.normcase(os.path.abspath(custom_r)))
                self.assertEqual(
                    os.path.normcase(os.path.abspath(store.resolve_kb_read_path("failure_ml.pt", fallback_path=failure_ml.MODEL_PATH))),
                    os.path.normcase(os.path.abspath(custom_c)),
                )
                self.assertEqual(
                    os.path.normcase(os.path.abspath(store.resolve_kb_read_path("qwen_reranker.pt", fallback_path=qwen_reranker.RERANKER_PATH))),
                    os.path.normcase(os.path.abspath(custom_r)),
                )

                saved_targets = []
                with mock.patch.object(failure_ml, "load_all_datasets", return_value=fake_rows), \
                     mock.patch.object(failure_ml, "mine_toxic_pairs", return_value={}), \
                     mock.patch.object(failure_ml, "train_critic", return_value=(fake_net, fake_comp)), \
                     mock.patch.object(failure_ml, "_save_critic_checkpoint", side_effect=lambda *a, **kw: saved_targets.append(a[5])):
                    failure_ml.fit_all()
                self.assertEqual(len(saved_targets), 1)
                self.assertEqual(os.path.normcase(os.path.abspath(saved_targets[0])), os.path.normcase(os.path.abspath(custom_c)))
                self.assertNotEqual(os.path.normcase(os.path.dirname(os.path.abspath(saved_targets[0]))), repo_kb)

                with mock.patch.object(qwen_reranker, "load_all_datasets", return_value=fake_rows), \
                     mock.patch.object(qwen_reranker, "_update_embedding_cache", return_value=(fake_cache, 0)), \
                     mock.patch.object(qwen_reranker, "_train_head", side_effect=lambda *a, **kw: QwenRerankerNet()):
                    qwen_reranker.fit_qwen_reranker_staged(device="cpu", epochs=1)
                self.assertTrue(os.path.exists(custom_r))

                # Also verify COMFYVIEW_V3_KB set after import (without explicit file vars)
                os.environ.pop("COMFYVIEW_FAILURE_ML_PATH", None)
                os.environ.pop("COMFYVIEW_RERANKER_PATH", None)
                os.environ["COMFYVIEW_V3_KB"] = custom_kb
                c_kb, r_kb = store.default_kb_paths()
                self.assertEqual(os.path.normcase(os.path.abspath(c_kb)),
                                 os.path.normcase(os.path.abspath(os.path.join(custom_kb, "failure_ml.pt"))))
                self.assertEqual(os.path.normcase(os.path.abspath(r_kb)),
                                 os.path.normcase(os.path.abspath(os.path.join(custom_kb, "qwen_reranker.pt"))))
                self.assertEqual(
                    os.path.normcase(os.path.abspath(store.resolve_kb_read_path("failure_ml.pt", fallback_path=failure_ml.MODEL_PATH))),
                    os.path.normcase(os.path.abspath(os.path.join(custom_kb, "failure_ml.pt"))),
                )
                saved_kb_targets = []
                with mock.patch.object(failure_ml, "load_all_datasets", return_value=fake_rows), \
                     mock.patch.object(failure_ml, "mine_toxic_pairs", return_value={}), \
                     mock.patch.object(failure_ml, "train_critic", return_value=(fake_net, fake_comp)), \
                     mock.patch.object(failure_ml, "_save_critic_checkpoint", side_effect=lambda *a, **kw: saved_kb_targets.append(a[5])):
                    failure_ml.fit_all()
                self.assertEqual(os.path.normcase(os.path.abspath(saved_kb_targets[0])),
                                 os.path.normcase(os.path.abspath(os.path.join(custom_kb, "failure_ml.pt"))))

    def test_drop_lora_producer_locked_clears_state_before_close(self):
        mgr = ml_worker.ModelManager(idle_unload_secs=0.0)
        observed = []

        class InspectingProducer:
            def __init__(self, should_raise=False):
                self.should_raise = should_raise
                self.closed = False

            def close(self):
                self.closed = True
                observed.append((mgr._lora_producer, mgr._lora_key, mgr._lora_label, list(mgr._loaded_labels)))
                if self.should_raise:
                    raise RuntimeError("close failed")

        p1 = InspectingProducer(should_raise=False)
        mgr._lora_producer = p1
        mgr._lora_key = ("k",)
        mgr._lora_label = "DummyLoRA"
        mgr._refresh_labels_locked()
        with mgr._lock:
            mgr._drop_lora_producer_locked()
        self.assertTrue(p1.closed)
        self.assertEqual(observed[0], (None, None, None, []))

        p2 = InspectingProducer(should_raise=True)
        mgr._lora_producer = p2
        mgr._lora_key = ("k2",)
        mgr._lora_label = "DummyLoRA2"
        mgr._refresh_labels_locked()
        with mgr._lock:
            mgr._drop_lora_producer_locked()
        self.assertTrue(p2.closed)
        self.assertIsNone(mgr._lora_producer)
        self.assertIsNone(mgr._lora_key)
        self.assertIsNone(mgr._lora_label)
        self.assertEqual(mgr._loaded_labels, [])


class TestJobsWorkRender(unittest.TestCase):
    def _setup_autoloop_env(self, tmp):
        out_dir = os.path.join(tmp, "output")
        runs_dir = os.path.join(tmp, "runs")
        week1 = os.path.join(runs_dir, "week1")
        os.makedirs(out_dir, exist_ok=True)
        os.makedirs(week1, exist_ok=True)
        with open(os.path.join(week1, "template_api.json"), "w", encoding="utf-8") as f:
            json.dump({"1": {"class_type": "KSampler", "inputs": {"seed": 1, "steps": 20}}}, f)
        with open(os.path.join(week1, "template_ui.json"), "w", encoding="utf-8") as f:
            json.dump({}, f)
        return out_dir, runs_dir

    def test_work_render_success_dup_and_resume(self):
        with tempfile.TemporaryDirectory() as tmp:
            out_dir, runs_dir = self._setup_autoloop_env(tmp)
            db_path = os.path.join(tmp, "render_ok.sqlite")

            # 1) Pre-existing image in _Keep
            keep_folder = os.path.join(out_dir, "r_ok")
            os.makedirs(os.path.join(keep_folder, "_Keep"), exist_ok=True)
            existing_png = os.path.join(keep_folder, "_Keep", "pre_exist.png")
            with open(existing_png, "wb") as f:
                f.write(b"\x89PNG\r\n\x1a\nOK")

            # 2) dup_of source image while target folder does NOT exist yet
            dup_src_dir = os.path.join(out_dir, "dup_src")
            os.makedirs(dup_src_dir, exist_ok=True)
            with open(os.path.join(dup_src_dir, "orig.png"), "wb") as f:
                f.write(b"\x89PNG\r\n\x1a\nDUP")
            dup_dst_dir = os.path.join(out_dir, "dup_dst_missing")

            # 3) Full ComfyUI HTTP render
            http_folder = os.path.join(out_dir, "r_http")
            os.makedirs(http_folder, exist_ok=True)

            class Handler(BaseHTTPRequestHandler):
                polls = 0

                def log_message(self, fmt, *args):
                    return

                def do_POST(self):
                    if self.path == "/prompt":
                        _ = self.rfile.read(int(self.headers.get("Content-Length", "0")))
                        body = json.dumps({"prompt_id": "pid-ok-1"}).encode()
                        self.send_response(200)
                        self.send_header("Content-Type", "application/json")
                        self.end_headers()
                        self.wfile.write(body)
                    else:
                        self.send_response(404)
                        self.end_headers()

                def do_GET(self):
                    if self.path == "/queue":
                        Handler.polls += 1
                        body = json.dumps({
                            "queue_running": [["x", "pid-ok-1"]] if Handler.polls == 1 else [],
                            "queue_pending": [],
                        }).encode()
                        self.send_response(200)
                        self.send_header("Content-Type", "application/json")
                        self.end_headers()
                        self.wfile.write(body)
                    elif self.path == "/history/pid-ok-1":
                        if Handler.polls <= 1:
                            body = json.dumps({}).encode()
                        else:
                            out_png = os.path.join(http_folder, "drawn_1.png")
                            with open(out_png, "wb") as f:
                                f.write(b"\x89PNG\r\n\x1a\nHTTP")
                            body = json.dumps({
                                "pid-ok-1": {
                                    "status": {"status_str": "success", "completed": True},
                                    "outputs": {"9": {"images": [{"type": "output", "subfolder": "r_http", "filename": "drawn_1.png"}]}},
                                }
                            }).encode()
                        self.send_response(200)
                        self.send_header("Content-Type", "application/json")
                        self.end_headers()
                        self.wfile.write(body)
                    else:
                        self.send_response(404)
                        self.end_headers()

            server = HTTPServer(("127.0.0.1", 0), Handler)
            url = f"http://127.0.0.1:{server.server_address[1]}"
            th = threading.Thread(target=server.serve_forever, daemon=True)
            th.start()
            try:
                import autoloop_real
                import auto_screen
                with connection(db_path) as con:
                    with batch(con):
                        j_pre = jobs.enqueue(con, "render", "k_pre", {
                            "folder": keep_folder, "name": "pre_exist", "text": "1girl, solo, smile",
                            "seed": 1, "cast": "solo", "round": "r1", "arm": "base",
                        })
                        j_dup = jobs.enqueue(con, "render", "k_dup", {
                            "folder": dup_dst_dir, "name": "copied", "dup_of": "orig", "dup_folder": dup_src_dir,
                            "text": "1girl, solo, blush", "seed": 2, "cast": "solo", "round": "r1", "arm": "base",
                        })
                        j_http = jobs.enqueue(con, "render", "k_http", {
                            "folder": http_folder, "name": "drawn_1", "text": "1girl, solo, outdoors",
                            "seed": 3, "cast": "solo", "round": "r1", "arm": "base",
                        })

                    with mock.patch.dict(os.environ, {"COMFYVIEW_COMFY_OUTPUT": out_dir, "COMFYVIEW_COMFY_URL": url}, clear=False), \
                         mock.patch.object(autoloop_real, "OUTPUT", out_dir), \
                         mock.patch.object(autoloop_real, "RUNS", runs_dir), \
                         mock.patch.object(autoloop_real, "URL", url), \
                         mock.patch.object(auto_screen, "build", side_effect=lambda tpl, ui, txt, w, h, s, rel, fn: {"1": {"inputs": {"seed": s}}}), \
                         mock.patch.object(jobs.time, "sleep", return_value=None):
                        jobs.work_render(con, flying_max=4)

                    for jid in (j_pre, j_dup, j_http):
                        st = con.execute("SELECT status FROM job WHERE id = ?", (jid,)).fetchone()[0]
                        self.assertEqual(st, "done")
                    self.assertTrue(os.path.exists(os.path.join(dup_dst_dir, "copied.png")))
                    self.assertEqual(con.execute("SELECT count(*) FROM render").fetchone()[0], 3)
                    self.assertEqual(con.execute("SELECT count(*) FROM job WHERE kind = 'tag'").fetchone()[0], 3)
            finally:
                server.shutdown()
                server.server_close()

    def test_work_render_exhausts_retries_to_failed_and_handles_missing_output(self):
        with tempfile.TemporaryDirectory() as tmp:
            out_dir, runs_dir = self._setup_autoloop_env(tmp)
            db_path = os.path.join(tmp, "render_fail.sqlite")
            f_dir = os.path.join(out_dir, "r_fail")
            os.makedirs(f_dir, exist_ok=True)
            counter = [0]

            class Handler(BaseHTTPRequestHandler):
                def log_message(self, fmt, *args):
                    return

                def do_POST(self):
                    _ = self.rfile.read(int(self.headers.get("Content-Length", "0")))
                    counter[0] += 1
                    idx = counter[0]
                    if idx % 3 == 0:
                        self.send_response(500)
                        self.end_headers()
                        return
                    body = json.dumps({"prompt_id": f"pid-f-{idx}"}).encode()
                    self.send_response(200)
                    self.send_header("Content-Type", "application/json")
                    self.end_headers()
                    self.wfile.write(body)

                def do_GET(self):
                    if self.path == "/queue":
                        body = json.dumps({"queue_running": [], "queue_pending": []}).encode()
                    elif self.path.startswith("/history/"):
                        pid = self.path.split("/")[-1]
                        num = int(pid.split("-")[-1])
                        if num % 3 == 1:
                            body = json.dumps({pid: {"status": {"status_str": "error", "completed": True}, "outputs": {}}}).encode()
                        else:
                            # Reports completed: True with missing output PNG on disk
                            body = json.dumps({
                                pid: {
                                    "status": {"status_str": "success", "completed": True},
                                    "outputs": {"9": {"images": [{"type": "output", "subfolder": "r_fail", "filename": "missing.png"}]}},
                                }
                            }).encode()
                    else:
                        self.send_response(404)
                        self.end_headers()
                        return
                    self.send_response(200)
                    self.send_header("Content-Type", "application/json")
                    self.end_headers()
                    self.wfile.write(body)

            server = HTTPServer(("127.0.0.1", 0), Handler)
            url = f"http://127.0.0.1:{server.server_address[1]}"
            th = threading.Thread(target=server.serve_forever, daemon=True)
            th.start()
            try:
                import autoloop_real
                import auto_screen
                with connection(db_path) as con:
                    with batch(con):
                        j_err = jobs.enqueue(con, "render", "k_err", {
                            "folder": f_dir, "name": "err", "text": "1girl, solo, smile",
                            "seed": 1, "cast": "solo", "round": "r1", "arm": "base",
                        })
                        j_miss = jobs.enqueue(con, "render", "k_miss", {
                            "folder": f_dir, "name": "miss", "text": "1girl, solo, blush",
                            "seed": 2, "cast": "solo", "round": "r1", "arm": "base",
                        })
                        j_500 = jobs.enqueue(con, "render", "k_500", {
                            "folder": f_dir, "name": "http500", "text": "1girl, solo, dress",
                            "seed": 3, "cast": "solo", "round": "r1", "arm": "base",
                        })

                    with mock.patch.dict(os.environ, {"COMFYVIEW_COMFY_OUTPUT": out_dir, "COMFYVIEW_COMFY_URL": url}, clear=False), \
                         mock.patch.object(autoloop_real, "OUTPUT", out_dir), \
                         mock.patch.object(autoloop_real, "RUNS", runs_dir), \
                         mock.patch.object(autoloop_real, "URL", url), \
                         mock.patch.object(auto_screen, "build", side_effect=lambda tpl, ui, txt, w, h, s, rel, fn: {"1": {"inputs": {"seed": s}}}), \
                         mock.patch.object(jobs.time, "sleep", return_value=None):
                        jobs.work_render(con, flying_max=4)

                    for jid in (j_err, j_miss, j_500):
                        st, att = con.execute("SELECT status, attempts FROM job WHERE id = ?", (jid,)).fetchone()
                        self.assertEqual((st, att), ("failed", jobs.MAX_ATTEMPTS))
                    self.assertEqual(con.execute("SELECT count(*) FROM job WHERE status = 'running'").fetchone()[0], 0)
            finally:
                server.shutdown()
                server.server_close()

    def test_work_render_survives_transient_poll_error(self):
        with tempfile.TemporaryDirectory() as tmp:
            out_dir, runs_dir = self._setup_autoloop_env(tmp)
            db_path = os.path.join(tmp, "render_poll.sqlite")
            f_dir = os.path.join(out_dir, "r_poll")
            os.makedirs(f_dir, exist_ok=True)
            q_calls = [0]
            h_calls = [0]

            class Handler(BaseHTTPRequestHandler):
                def log_message(self, fmt, *args):
                    return

                def do_POST(self):
                    _ = self.rfile.read(int(self.headers.get("Content-Length", "0")))
                    body = json.dumps({"prompt_id": "pid-poll-1"}).encode()
                    self.send_response(200)
                    self.send_header("Content-Type", "application/json")
                    self.end_headers()
                    self.wfile.write(body)

                def do_GET(self):
                    if self.path == "/queue":
                        q_calls[0] += 1
                        if q_calls[0] == 1:
                            self.send_response(503)
                            self.end_headers()
                            return
                        body = json.dumps({"queue_running": [], "queue_pending": []}).encode()
                    elif self.path == "/history/pid-poll-1":
                        h_calls[0] += 1
                        if h_calls[0] == 1:
                            self.send_response(503)
                            self.end_headers()
                            return
                        with open(os.path.join(f_dir, "ok.png"), "wb") as f:
                            f.write(b"\x89PNG\r\n\x1a\nPOLLOK")
                        body = json.dumps({
                            "pid-poll-1": {
                                "status": {"status_str": "success", "completed": True},
                                "outputs": {"9": {"images": [{"type": "output", "subfolder": "r_poll", "filename": "ok.png"}]}},
                            }
                        }).encode()
                    else:
                        self.send_response(404)
                        self.end_headers()
                        return
                    self.send_response(200)
                    self.send_header("Content-Type", "application/json")
                    self.end_headers()
                    self.wfile.write(body)

            server = HTTPServer(("127.0.0.1", 0), Handler)
            url = f"http://127.0.0.1:{server.server_address[1]}"
            th = threading.Thread(target=server.serve_forever, daemon=True)
            th.start()
            try:
                import autoloop_real
                import auto_screen
                with connection(db_path) as con:
                    with batch(con):
                        jid = jobs.enqueue(con, "render", "k_poll", {
                            "folder": f_dir, "name": "ok", "text": "1girl, solo, smile",
                            "seed": 5, "cast": "solo", "round": "r1", "arm": "base",
                        })
                    with mock.patch.dict(os.environ, {"COMFYVIEW_COMFY_OUTPUT": out_dir, "COMFYVIEW_COMFY_URL": url}, clear=False), \
                         mock.patch.object(autoloop_real, "OUTPUT", out_dir), \
                         mock.patch.object(autoloop_real, "RUNS", runs_dir), \
                         mock.patch.object(autoloop_real, "URL", url), \
                         mock.patch.object(auto_screen, "build", side_effect=lambda tpl, ui, txt, w, h, s, rel, fn: {"1": {"inputs": {"seed": s}}}), \
                         mock.patch.object(jobs.time, "sleep", return_value=None):
                        jobs.work_render(con, flying_max=4)

                    st, att = con.execute("SELECT status, attempts FROM job WHERE id = ?", (jid,)).fetchone()
                    self.assertEqual((st, att), ("done", 1))
            finally:
                server.shutdown()
                server.server_close()


class TestPixaiEvalCleanup(unittest.TestCase):
    def _seed_eval_db(self, db_path, files):
        with connection(db_path) as con:
            with batch(con):
                for idx, fp in enumerate(files):
                    rid = store.add_render(con, f"1girl, solo, tag_{idx}", 1, "week1", "eval:r1:base:solo",
                                           None, "solo", fp)
                    store.set_tagger(con, rid, pixai_eval.EVA_NAME, {"smile": 0.9})
                    store.set_label(con, rid, "judge", "pass")

    def test_run_pixai_tagging_persists_valid_skips_corrupt_and_cleans_handles(self):
        from PIL import Image
        with tempfile.TemporaryDirectory() as tmp:
            db_path = os.path.join(tmp, "pixai.sqlite")
            good_png = os.path.join(tmp, "good.png")
            bad_png = os.path.join(tmp, "corrupt.png")
            Image.new("RGB", (32, 32), (10, 20, 30)).save(good_png)
            with open(bad_png, "wb") as f:
                f.write(b"\x89PNG\r\n\x1a\nbad")
            self._seed_eval_db(db_path, [good_png, bad_png])

            class FakeProc:
                size = 64

            class FakeModel:
                config = SimpleNamespace(tags=["smile", "outdoors", "rare_tag"])

                def to(self, dev):
                    return self

                def eval(self):
                    return self

                def __call__(self, t_in):
                    return torch.tensor([[3.0, -5.0, 0.0]], dtype=torch.float32)

            fake_tf = SimpleNamespace(
                AutoImageProcessor=SimpleNamespace(from_pretrained=lambda *a, **kw: FakeProc()),
                AutoModel=SimpleNamespace(from_pretrained=lambda *a, **kw: FakeModel()),
            )
            with mock.patch.dict(sys.modules, {"transformers": fake_tf}), \
                 mock.patch.object(pixai_eval, "connection", lambda: connection(db_path)), \
                 mock.patch.object(pixai_eval, "where", side_effect=lambda p: "trash" if os.path.basename(p) == "good.png" else "pass"), \
                 mock.patch.object(torch.cuda, "is_available", return_value=False):
                pixai_eval.run_pixai_tagging()

            with connection(db_path) as con:
                rows = con.execute("SELECT tags FROM tagger WHERE tagger = ?", (pixai_eval.PIXAI_NAME,)).fetchall()
            self.assertEqual(len(rows), 1)
            tags_saved = json.loads(rows[0][0])
            self.assertIn("smile", tags_saved)
            self.assertIn("rare_tag", tags_saved)
            self.assertNotIn("outdoors", tags_saved)

    def test_run_pixai_tagging_oom_still_releases_vram(self):
        from PIL import Image
        with tempfile.TemporaryDirectory() as tmp:
            db_path = os.path.join(tmp, "pixai_oom.sqlite")
            good_png = os.path.join(tmp, "good.png")
            Image.new("RGB", (32, 32), (10, 20, 30)).save(good_png)
            self._seed_eval_db(db_path, [good_png])

            class FakeProc:
                size = 64

            class OOMModel:
                config = SimpleNamespace(tags=["smile"])

                def to(self, dev):
                    return self

                def eval(self):
                    return self

                def __call__(self, t_in):
                    raise RuntimeError("CUDA out of memory")

            fake_tf = SimpleNamespace(
                AutoImageProcessor=SimpleNamespace(from_pretrained=lambda *a, **kw: FakeProc()),
                AutoModel=SimpleNamespace(from_pretrained=lambda *a, **kw: OOMModel()),
            )
            cuda_avail_mock = {"return_value": True} if torch.cuda.is_available() else {"side_effect": [False, True]}
            with mock.patch.dict(sys.modules, {"transformers": fake_tf}), \
                 mock.patch.object(pixai_eval, "connection", lambda: connection(db_path)), \
                 mock.patch.object(pixai_eval, "where", return_value="trash"), \
                 mock.patch.object(torch.cuda, "is_available", **cuda_avail_mock), \
                 mock.patch.object(torch.cuda, "empty_cache") as m_empty, \
                 mock.patch.object(torch.cuda, "ipc_collect") as m_ipc:
                with self.assertRaises(RuntimeError):
                    pixai_eval.run_pixai_tagging()
            self.assertGreaterEqual(m_empty.call_count, 1)
            self.assertGreaterEqual(m_ipc.call_count, 1)

    def test_ml_worker_pixai_eval_unloads_vram_before_and_after(self):
        mgr = ml_worker.ModelManager(idle_unload_secs=0.0)
        with mock.patch.object(mgr, "unload_vram", wraps=mgr.unload_vram) as m_unl, \
             mock.patch.object(pixai_eval, "run_pixai_tagging") as m_tag, \
             mock.patch.object(pixai_eval, "evaluate_comparison") as m_eval:
            self.assertEqual(mgr.run_pixai_eval({"action": "tag"}), {"ok": True, "action": "tag"})
            self.assertEqual(m_tag.call_count, 1)
            self.assertEqual(m_unl.call_count, 2)

            m_eval.side_effect = RuntimeError("eval boom")
            with self.assertRaises(RuntimeError):
                mgr.run_pixai_eval({"action": "eval"})
            self.assertEqual(m_unl.call_count, 4)
            self.assertFalse(mgr.status()["busy"])
            with self.assertRaises(ml_worker.InvalidParamsError):
                mgr.run_pixai_eval({"action": "bad"})


class TestMlWorkerTrainingRpcsAndIsolation(unittest.TestCase):
    def test_training_rpcs_unload_vram_forward_progress_and_validate_params(self):
        events = []

        class CaptureIO:
            def send_result(self, req_id, result):
                events.append(("result", req_id, result))

            def send_error(self, req_id, code, message, data=None):
                events.append(("error", req_id, code, message))

            def send_progress(self, req_id, pct, stage):
                events.append(("progress", req_id, pct, stage))

        srv = ml_worker.MLWorkerServer(CaptureIO(), idle_unload_secs=0.0)
        try:
            def fake_train_run(**kw):
                cb = kw.get("progress_cb")
                if cb:
                    cb(50.0, "Training LoRA_keep")
                return {"status": "promoted", "reasons": [], "snapshot_dir": "prev_1", "metrics": {}}

            with mock.patch.object(srv.manager, "unload_vram", wraps=srv.manager.unload_vram) as m_unl, \
                 mock.patch.object(lora_retrain, "train_run", side_effect=fake_train_run), \
                 mock.patch.object(lora_lm, "build_suite") as m_build, \
                 mock.patch.object(lora_lm, "train_all", side_effect=RuntimeError("lm boom")), \
                 mock.patch.object(lora_lm, "evaluate_suite"), \
                 mock.patch.object(failure_ml, "fit_all") as m_f_fit, \
                 mock.patch.object(failure_ml, "evaluate_offline") as m_f_eval, \
                 mock.patch.object(qwen_reranker, "fit_qwen_reranker_staged", return_value={"n_rows": 4}) as m_q_fit:
                srv.handle_line(json.dumps({"jsonrpc": "2.0", "id": 1, "method": "lora_retrain", "params": {"action": "train", "only": "keep"}}))
                srv.handle_line(json.dumps({"jsonrpc": "2.0", "id": 2, "method": "lora_lm", "params": {"action": "build"}}))
                srv.handle_line(json.dumps({"jsonrpc": "2.0", "id": 3, "method": "lora_lm", "params": {"action": "train-all"}}))
                srv.handle_line(json.dumps({"jsonrpc": "2.0", "id": 4, "method": "failure_ml", "params": {"action": "fit"}}))
                srv.handle_line(json.dumps({"jsonrpc": "2.0", "id": 5, "method": "failure_ml", "params": {"action": "eval"}}))
                srv.handle_line(json.dumps({"jsonrpc": "2.0", "id": 6, "method": "qwen_reranker", "params": {"action": "fit", "epochs": 2}}))
                srv._wait_in_flight()

            self.assertEqual(m_build.call_count, 1)
            self.assertEqual(m_f_fit.call_count, 1)
            self.assertEqual(m_f_eval.call_count, 1)
            self.assertEqual(m_q_fit.call_count, 1)
            # train (2) + train-all exception (2) + failure_ml fit (2) + eval (2) + qwen fit (2) = 10
            self.assertEqual(m_unl.call_count, 10)
            self.assertIn(("progress", 1, 50.0, "Training LoRA_keep"), events)
            self.assertTrue(any(e[0] == "error" and e[1] == 3 and e[2] == ml_worker.JSONRPC_INTERNAL_ERROR for e in events))
            self.assertFalse(srv.manager.status()["busy"])

            # Cache reset before re-init: if QwenReranker(...) raises after closing old, _qwen must stay None
            old_qw = mock.MagicMock()
            srv.manager._qwen = old_qw
            srv.manager._qwen_key = ("cpu", "old.pt", 1.0)
            srv.manager._qwen_label = "QwenReranker(cpu)"
            srv.manager._refresh_labels_locked()
            with mock.patch.object(qwen_reranker, "QwenReranker", side_effect=RuntimeError("load fail")):
                with self.assertRaises(RuntimeError):
                    srv.manager.run_qwen_reranker({"action": "score", "prompts": ["smile"], "device": "cpu", "path": "new.pt"})
            old_qw.close.assert_called_once()
            self.assertIsNone(srv.manager._qwen)
            self.assertIsNone(srv.manager._qwen_key)
            self.assertEqual(srv.manager.status()["loaded"], [])
        finally:
            srv.executor.shutdown(wait=True)

    def test_isolated_env_never_targets_repo_kb_and_keeps_fd1_clean(self):
        repo_kb = os.path.normcase(os.path.abspath(os.path.join(HERE, "kb")))
        for mode in ("v3_data", "appdata"):
            with tempfile.TemporaryDirectory() as tmp:
                env = os.environ.copy()
                for k in ("COMFYVIEW_V3_DATA", "COMFYVIEW_V3_DB", "COMFYVIEW_V3_KB", "COMFYVIEW_FAILURE_ML_PATH", "COMFYVIEW_RERANKER_PATH"):
                    env.pop(k, None)
                if mode == "v3_data":
                    iso_data = os.path.join(tmp, "v3_iso")
                    env["COMFYVIEW_V3_DATA"] = iso_data
                else:
                    appdata = os.path.join(tmp, "roaming")
                    env["APPDATA"] = appdata
                    iso_data = os.path.join(appdata, "com.kill9.comfyview", "preference-lab", "v3")

                launcher = (
                    "import os, sys\n"
                    "from unittest import mock\n"
                    "from v3 import failure_ml, lora_retrain, ml_worker, qwen_reranker\n"
                    "recorded = {}\n"
                    "def fake_fit_all(_args=None, out_path=None):\n"
                    "    print('PY_NOISE_FML')\n"
                    "    os.write(1, b'FD1_NOISE_FML\\n')\n"
                    "    if not out_path or os.path.normcase(os.path.dirname(os.path.abspath(out_path))) == os.path.normcase(os.path.abspath(os.path.join(os.path.dirname(failure_ml.__file__), 'kb'))):\n"
                    "        raise AssertionError(f'unsafe failure_ml out_path: {out_path!r}')\n"
                    "    recorded['failure_ml_out'] = out_path\n"
                    "def fake_qwen_fit(out_path, **kw):\n"
                    "    print('PY_NOISE_QWEN')\n"
                    "    os.write(1, b'FD1_NOISE_QWEN\\n')\n"
                    "    recorded['qwen_out'] = out_path\n"
                    "    recorded['qwen_cur'] = kw.get('current_path')\n"
                    "    return {'ok': True, 'out': out_path}\n"
                    "def fake_train_run(**kw):\n"
                    "    print('PY_NOISE_RETRAIN')\n"
                    "    os.write(1, b'FD1_NOISE_RETRAIN\\n')\n"
                    "    c, r = lora_retrain._default_kb_paths()\n"
                    "    recorded['retrain_kb'] = [c, r]\n"
                    "    return {'status': 'promoted', 'kb': [c, r]}\n"
                    "proto = ml_worker.ProtoIO.from_isolated_stdio()\n"
                    "srv = ml_worker.MLWorkerServer(proto, idle_unload_secs=0.0)\n"
                    "with mock.patch.object(failure_ml, 'fit_all', side_effect=fake_fit_all), \\\n"
                    "     mock.patch.object(qwen_reranker, 'fit_qwen_reranker_staged', side_effect=fake_qwen_fit), \\\n"
                    "     mock.patch.object(lora_retrain, 'train_run', side_effect=fake_train_run):\n"
                    "    srv.serve(sys.stdin)\n"
                    "proto.close()\n"
                )
                proc = subprocess.Popen(
                    [sys.executable, "-X", "utf8", "-u", "-W", "ignore", "-c", launcher],
                    cwd=TOOLS,
                    env=env,
                    stdin=subprocess.PIPE,
                    stdout=subprocess.PIPE,
                    stderr=subprocess.PIPE,
                    text=True,
                    encoding="utf-8",
                )
                try:
                    reqs = [
                        json.dumps({"jsonrpc": "2.0", "id": 1, "method": "failure_ml", "params": {"action": "fit"}}),
                        json.dumps({"jsonrpc": "2.0", "id": 2, "method": "qwen_reranker", "params": {"action": "fit"}}),
                        json.dumps({"jsonrpc": "2.0", "id": 3, "method": "lora_retrain", "params": {"action": "train"}}),
                        json.dumps({"jsonrpc": "2.0", "id": 4, "method": "shutdown"}),
                    ]
                    out, err = proc.communicate("\n".join(reqs) + "\n", timeout=60)
                    self.assertEqual(proc.returncode, 0, f"stderr={err}")
                    frames = [json.loads(ln) for ln in out.splitlines() if ln.strip()]
                    by_id = {f["id"]: f["result"] for f in frames if "id" in f}
                    self.assertTrue(by_id[1]["ok"])
                    q_out = os.path.normcase(os.path.abspath(by_id[2]["out"]))
                    self.assertTrue(q_out.startswith(os.path.normcase(os.path.abspath(iso_data))))
                    self.assertFalse(q_out.startswith(repo_kb))
                    for p in by_id[3]["kb"]:
                        np_p = os.path.normcase(os.path.abspath(p))
                        self.assertTrue(np_p.startswith(os.path.normcase(os.path.abspath(iso_data))))
                        self.assertFalse(np_p.startswith(repo_kb))
                    self.assertIn("FD1_NOISE_FML", err)
                    self.assertIn("FD1_NOISE_QWEN", err)
                    self.assertIn("FD1_NOISE_RETRAIN", err)
                finally:
                    if proc.poll() is None:
                        proc.kill()
                        proc.wait(timeout=5)

    def test_qwen_reranker_fit_staged_synthetic_cpu(self):
        with tempfile.TemporaryDirectory() as tmp:
            db_path = os.path.join(tmp, "qr.sqlite")
            cache_path = os.path.join(tmp, "emb_cache.npz")
            prior_path = os.path.join(tmp, "prior_qr.pt")
            out_path = os.path.join(tmp, "out_qr.pt")

            rows = []
            rng = np.random.default_rng(123)
            pids = []
            embs = []
            for i in range(40):
                is_keep = 1 if i % 2 == 0 else 0
                is_trash = 1 if i % 5 == 0 else 0
                tags = ["smile", "outdoors"] if is_keep else ["frown", "indoors"]
                all_t = ["1girl", "solo"] + tags
                rows.append({
                    "round": "r9", "slot": i // 2, "cast": "solo",
                    "tags": tags, "all": all_t, "fail": 0, "trash": is_trash, "keep": is_keep,
                })
                txt = ", ".join(all_t)
                pid = sha1(txt)
                if pid not in pids:
                    pids.append(pid)
                    base = np.ones(1024, dtype=np.float16) * (0.2 if is_keep else -0.2)
                    embs.append((base + rng.normal(0, 0.05, 1024).astype(np.float16)).astype(np.float16))

            with open(cache_path, "wb") as f:
                np.savez_compressed(f, pids=np.array(pids, dtype=object), emb=np.stack(embs))
            prior_net = QwenRerankerNet()
            torch.save({"state_dict": prior_net.state_dict(), "trained_rounds": ["r8"], "oos_metrics": {"keep_auc": 0.7}}, prior_path)

            with mock.patch.object(qwen_reranker, "load_all_datasets", return_value=rows):
                res = qwen_reranker.fit_qwen_reranker_staged(
                    out_path, current_path=prior_path, device="cpu", epochs=2, db_path=db_path, cache_path=cache_path
                )

            self.assertEqual(res["n_rows"], 40)
            self.assertEqual(res["new_encoded"], 0)
            self.assertTrue(os.path.exists(out_path))
            self.assertFalse(os.path.exists(out_path + ".tmp"))
            ckpt = torch.load(out_path, map_location="cpu", weights_only=False)
            self.assertIn("oos_metrics", ckpt)
            self.assertEqual(ckpt["trained_rounds"], ["r9"])


class TestReadonlyRuntimeIsolation(unittest.TestCase):
    def test_store_and_retrain_always_route_data_and_kb_to_appdata_never_here(self):
        repo_here = os.path.normcase(os.path.abspath(store.HERE))
        repo_kb = os.path.normcase(os.path.abspath(os.path.join(store.HERE, "kb")))
        with tempfile.TemporaryDirectory() as tmp:
            app_dir = os.path.join(tmp, "custom_app_data")
            v3_dir = os.path.join(tmp, "explicit_v3")
            roaming = os.path.join(tmp, "UserProf", "AppData", "Roaming")
            user_prof = os.path.join(tmp, "UserProf")

            # 1) COMFYVIEW_APP_DATA_DIR precedence when COMFYVIEW_V3_DATA unset
            clean_env = {
                "COMFYVIEW_V3_DATA": "",
                "COMFYVIEW_V3_KB": "",
                "COMFYVIEW_FAILURE_ML_PATH": "",
                "COMFYVIEW_RERANKER_PATH": "",
                "COMFYVIEW_APP_DATA_DIR": app_dir,
                "APPDATA": roaming,
                "USERPROFILE": user_prof,
            }
            with mock.patch.dict(os.environ, clean_env, clear=False):
                expected_v3 = os.path.join(app_dir, "preference-lab", "v3")
                self.assertEqual(os.path.normcase(os.path.abspath(store._active_data_dir())),
                                 os.path.normcase(os.path.abspath(expected_v3)))
                c_p, r_p = store.default_kb_paths()
                self.assertEqual(os.path.normcase(os.path.abspath(c_p)),
                                 os.path.normcase(os.path.abspath(os.path.join(expected_v3, "kb", "failure_ml.pt"))))
                self.assertEqual(os.path.normcase(os.path.abspath(r_p)),
                                 os.path.normcase(os.path.abspath(os.path.join(expected_v3, "kb", "qwen_reranker.pt"))))

            # 2) Non-isolated real APPDATA (APPDATA == USERPROFILE/AppData/Roaming) STILL writes kb under APPDATA, NEVER HERE/kb
            real_profile_env = {
                "COMFYVIEW_V3_DATA": "",
                "COMFYVIEW_V3_KB": "",
                "COMFYVIEW_FAILURE_ML_PATH": "",
                "COMFYVIEW_RERANKER_PATH": "",
                "COMFYVIEW_APP_DATA_DIR": "",
                "APPDATA": roaming,
                "USERPROFILE": user_prof,
            }
            with mock.patch.dict(os.environ, real_profile_env, clear=False):
                expected_roaming_v3 = os.path.join(roaming, "com.kill9.comfyview", "preference-lab", "v3")
                self.assertEqual(os.path.normcase(os.path.abspath(store._active_data_dir())),
                                 os.path.normcase(os.path.abspath(expected_roaming_v3)))
                c_p, r_p = store.default_kb_paths()
                for p in (c_p, r_p):
                    norm_p = os.path.normcase(os.path.abspath(p))
                    self.assertFalse(norm_p.startswith(repo_kb), f"KB path leaked into HERE/kb: {p}")
                    self.assertTrue(norm_p.startswith(os.path.normcase(os.path.abspath(expected_roaming_v3))))
                rc_p, rr_p = lora_retrain._default_kb_paths()
                for p in (rc_p, rr_p):
                    norm_p = os.path.normcase(os.path.abspath(p))
                    self.assertFalse(norm_p.startswith(repo_kb), f"retrain KB path leaked into HERE/kb: {p}")

            # 3) Empty APPDATA + empty COMFYVIEW_APP_DATA_DIR falls back to tempdir, NEVER HERE
            empty_env = {
                "COMFYVIEW_V3_DATA": "",
                "COMFYVIEW_APP_DATA_DIR": "",
                "APPDATA": "",
            }
            with mock.patch.dict(os.environ, empty_env, clear=False):
                d = os.path.normcase(os.path.abspath(store._active_data_dir()))
                self.assertFalse(d.startswith(repo_here), f"_active_data_dir fell back to HERE: {d}")
                self.assertTrue(d.startswith(os.path.normcase(os.path.abspath(tempfile.gettempdir()))))

            # 4) Explicit COMFYVIEW_V3_DATA wins over COMFYVIEW_APP_DATA_DIR
            with mock.patch.dict(os.environ, {"COMFYVIEW_V3_DATA": v3_dir, "COMFYVIEW_APP_DATA_DIR": app_dir}, clear=False):
                self.assertEqual(os.path.normcase(os.path.abspath(store._active_data_dir())),
                                 os.path.normcase(os.path.abspath(v3_dir)))

    def test_treegen_lexicon_resolution_and_readonly_overlay_without_scipy(self):
        import treegen

        exe_name = "comfyview-gpui.exe" if os.name == "nt" else "comfyview-gpui"
        with tempfile.TemporaryDirectory() as tmp:
            ro_install = os.path.join(tmp, "install_ro")
            exp_mc = os.path.join(ro_install, "ai-composer", "experiments", "multicast")
            os.makedirs(exp_mc, exist_ok=True)
            beside_exe = os.path.join(ro_install, exe_name)
            with open(beside_exe, "wb") as f:
                f.write(b"stub-exe")

            env_override_exe = os.path.join(tmp, "env_override_" + exe_name)
            with open(env_override_exe, "wb") as f:
                f.write(b"stub-env-exe")

            # Beside-exe resolution without Cargo target/ or env vars
            clean_env = {
                "COMFYVIEW_LEXICON_BIN": "",
                "COMFYVIEW_LAB_BIN": "",
                "CARGO_TARGET_DIR": "",
            }
            with mock.patch.dict(os.environ, clean_env, clear=False), \
                 mock.patch.object(treegen, "HERE", exp_mc):
                resolved = treegen._resolve_lexicon_bin()
                self.assertEqual(
                    os.path.normcase(os.path.abspath(resolved)),
                    os.path.normcase(os.path.abspath(beside_exe)),
                )

            # COMFYVIEW_LEXICON_BIN takes precedence over beside-exe
            with mock.patch.dict(os.environ, {**clean_env, "COMFYVIEW_LEXICON_BIN": env_override_exe}, clear=False), \
                 mock.patch.object(treegen, "HERE", exp_mc):
                self.assertEqual(
                    os.path.normcase(os.path.abspath(treegen._resolve_lexicon_bin())),
                    os.path.normcase(os.path.abspath(env_override_exe)),
                )

            # Seed components.json inside read-only dir; newly classified tags write ONLY to %APPDATA% overlay
            seed_cache = os.path.join(exp_mc, "components.json")
            with open(seed_cache, "w", encoding="utf-8") as f:
                json.dump({"smile": "expression"}, f)
            with open(seed_cache, "rb") as f:
                seed_before = f.read()
            v3_data = os.path.join(tmp, "appdata_v3")

            calls = []

            def fake_run(cmd, **kw):
                calls.append(cmd)
                src_p, dst_p = cmd[2], cmd[3]
                with open(src_p, encoding="utf-8") as fh:
                    tags = [ln.strip() for ln in fh if ln.strip()]
                with open(dst_p, "w", encoding="utf-8") as out:
                    for t in tags:
                        out.write(json.dumps({"tag": t, "component": "clothing"}) + "\n")
                return SimpleNamespace(returncode=0)

            blocked_mods = {
                "scipy": None,
                "scipy.sparse": None,
                "sklearn": None,
                "autoloop_real": None,
            }
            overlay_env = {
                "COMFYVIEW_V3_DATA": v3_data,
                "COMFYVIEW_LEXICON_BIN": beside_exe,
                "COMFYVIEW_READONLY_CACHE": "0",
            }
            with mock.patch.dict(os.environ, overlay_env, clear=False), \
                 mock.patch.dict(sys.modules, blocked_mods), \
                 mock.patch.object(treegen, "HERE", exp_mc), \
                 mock.patch.object(treegen, "COMPONENTS_CACHE", seed_cache), \
                 mock.patch.object(treegen.subprocess, "run", side_effect=fake_run):
                known = treegen.components(["smile", "brand_new_garment_xyz"])
                self.assertEqual(known["smile"], "expression")
                self.assertEqual(known["brand_new_garment_xyz"], "clothing")
                self.assertEqual(len(calls), 1)

                # Seed file and its directory must remain completely untouched
                with open(seed_cache, "rb") as fh:
                    self.assertEqual(fh.read(), seed_before)
                self.assertEqual(os.listdir(exp_mc), ["components.json"])

                # Overlay file must exist under v3_data
                overlay_file = os.path.join(v3_data, "lexicon_components.json")
                self.assertTrue(os.path.isfile(overlay_file))
                with open(overlay_file, encoding="utf-8") as fh:
                    overlay_data = json.load(fh)
                self.assertEqual(overlay_data.get("brand_new_garment_xyz"), "clothing")

                # Second call must hit the overlay cache without invoking subprocess again
                known2 = treegen.components(["smile", "brand_new_garment_xyz"])
                self.assertEqual(known2["brand_new_garment_xyz"], "clothing")
                self.assertEqual(len(calls), 1)

    def test_roc_auc_np_matches_exact_tie_averaged_values_without_sklearn(self):
        blocked = {
            "sklearn": None,
            "sklearn.metrics": None,
            "scipy": None,
            "scipy.sparse": None,
        }
        with mock.patch.dict(sys.modules, blocked):
            self.assertAlmostEqual(failure_ml.roc_auc_np([0, 0, 1, 1], [0.1, 0.2, 0.8, 0.9]), 1.0, places=12)
            self.assertAlmostEqual(failure_ml.roc_auc_np([0, 0, 1, 1], [0.9, 0.8, 0.2, 0.1]), 0.0, places=12)
            self.assertAlmostEqual(failure_ml.roc_auc_np([0, 1, 0, 1], [0.2, 0.5, 0.5, 0.9]), 0.875, places=12)
            self.assertAlmostEqual(failure_ml.roc_auc_np([0, 1, 0, 1], [0.5, 0.5, 0.5, 0.5]), 0.5, places=12)
            self.assertAlmostEqual(
                failure_ml.roc_auc_np([0, 0, 1, 1, 0, 1], [-1.0, 0.0, 0.0, 0.0, 1.0, 2.0]),
                2.0 / 3.0,
                places=12,
            )
            self.assertAlmostEqual(failure_ml._auc([0, 1, 0, 1], [0.2, 0.5, 0.5, 0.9]), 0.875, places=12)
            self.assertIsNone(failure_ml._auc([0, 0, 0], [0.1, 0.2, 0.3]))
            self.assertIsNone(failure_ml._auc([], []))

    def test_near_and_ml_worker_preimport_require_zero_scipy_or_sklearn(self):
        import builtins
        import inspect

        blocked = {
            "scipy": None,
            "scipy.sparse": None,
            "scipy.linalg": None,
            "scipy.special": None,
            "sklearn": None,
            "sklearn.metrics": None,
            "sklearn.linear_model": None,
        }
        real_import = builtins.__import__

        def guarded_import(name, *args, **kwargs):
            root = name.split(".", 1)[0]
            if root in ("scipy", "sklearn"):
                raise AssertionError(f"forbidden runtime import attempted: {name}")
            return real_import(name, *args, **kwargs)

        with mock.patch.dict(sys.modules, blocked), mock.patch.object(builtins, "__import__", side_effect=guarded_import):
            near = Near([
                ("solo", ["smile", "outdoors", "blue eyes"]),
                ("solo", ["long hair", "classroom"]),
                ("pair", ["smile", "indoors"]),
            ])
            self.assertEqual(near("solo", {"smile", "outdoors", "blue eyes"}), 1.0)
            self.assertEqual(near("solo", {"smile", "outdoors", "red hair"}), 0.5)
            self.assertEqual(near("solo", {"indoors"}), 0.0)
            self.assertEqual(
                near.max_jaccard_batch("pair", [{"smile", "indoors"}, {"smile"}, {"classroom"}]),
                [1.0, 0.5, 0.0],
            )
            # Also verify _preimport_native_libs never touches scipy or sklearn
            src = inspect.getsource(ml_worker._preimport_native_libs)
            self.assertNotIn("scipy", src)
            self.assertNotIn("sklearn", src)
            with mock.patch.object(ml_worker, "_NATIVE_PREIMPORTED", False):
                ml_worker._preimport_native_libs()

    def test_ml_worker_auto_device_falls_back_to_cpu_on_cuda_init_failure_while_explicit_cuda_raises(self):
        from v3 import gen as v3_gen, lora_produce as v3_lp

        # 1) run_lora_produce: device="auto" falls back; device="cuda" still raises
        mgr = ml_worker.ModelManager(idle_unload_secs=0.0)
        progress_events = []

        class FakeProducer:
            def __init__(self, rng, *args, **kwargs):
                if kwargs.get("device") == "cuda":
                    raise RuntimeError("CUDA driver version is insufficient for CUDA runtime version")
                self.rng = rng
                self.dev = "cpu"
                self.qwen_reranker = None

            def produce_batch(self, casts, **kwargs):
                for _ in casts:
                    yield (["1girl", "solo", "smile"], {"arm": "exploit", "vocab_hash": "abc"}, [])

            def save(self):
                pass

            def close(self):
                pass

        with mock.patch.object(torch.cuda, "is_available", return_value=True), \
             mock.patch.object(qwen_reranker, "comfy_is_busy", return_value=False), \
             mock.patch.object(v3_lp, "MultiLoRAArmProducer", side_effect=FakeProducer), \
             mock.patch.object(mgr, "unload_vram", wraps=mgr.unload_vram) as m_unl:
            res = mgr.run_lora_produce(
                {"count": 1, "device": "auto", "no_ledger": True},
                progress_cb=lambda pct, stage: progress_events.append((pct, stage)),
            )
            self.assertEqual(res["device"], "cpu (CUDA driver fallback)")
            self.assertEqual(res["prompts"], ["1girl, solo, smile"])
            self.assertIn((0.0, "DEVICE cpu (CUDA driver fallback)"), progress_events)
            self.assertGreaterEqual(m_unl.call_count, 1)
            cuda_st = mgr.status()["cuda"]
            self.assertIn("CUDA driver version is insufficient", cuda_st.get("fallback_reason") or "")

            with self.assertRaises(RuntimeError):
                mgr.run_lora_produce({"count": 1, "device": "cuda", "no_ledger": True})

        # 2) run_lora_retrain: device="auto" falls back; device="cuda" still raises
        mgr2 = ml_worker.ModelManager(idle_unload_secs=0.0)
        retrain_progress = []
        seen_devs = []

        def fake_train_run(**kw):
            seen_devs.append(kw.get("device"))
            if kw.get("device") in ("auto", "cuda"):
                raise RuntimeError("CUDA error: no kernel image is available for execution on the device")
            return {"status": "promoted", "reasons": [], "snapshot_dir": "prev_1", "metrics": {"device": "cpu"}}

        with mock.patch.object(lora_retrain, "train_run", side_effect=fake_train_run):
            res2 = mgr2.run_lora_retrain(
                {"action": "train", "device": "auto"},
                progress_cb=lambda pct, stage: retrain_progress.append((pct, stage)),
            )
            self.assertEqual(seen_devs, ["auto", "cpu"])
            self.assertEqual(res2["device"], "cpu (CUDA driver fallback)")
            self.assertEqual(res2["metrics"]["device"], "cpu (CUDA driver fallback)")
            self.assertTrue(any(stage == "DEVICE cpu (CUDA driver fallback)" for _, stage in retrain_progress))
            self.assertIn("no kernel image", mgr2.status()["cuda"].get("fallback_reason") or "")

            with self.assertRaises(RuntimeError):
                mgr2.run_lora_retrain({"action": "train", "device": "cuda"})

        # 3) run_gen: device="auto" falls back; device="cuda" still raises
        mgr3 = ml_worker.ModelManager(idle_unload_secs=0.0)

        class FakeGen:
            def __init__(self, rng, device="cpu", model_dir=None):
                if device == "cuda":
                    raise RuntimeError("CUDA initialization: driver too old")
                self.rng = rng
                self.dev = "cpu"
                self.last = {"plan": {"cast": "solo"}}

            def set_algo(self, algo):
                self.algo = algo

            def one(self, cast=None):
                return ["1girl", "solo", "smile"]

        with mock.patch.object(torch.cuda, "is_available", return_value=True), \
             mock.patch.object(v3_gen, "Gen", side_effect=FakeGen):
            res3 = mgr3.run_gen({"n": 1, "device": "auto"})
            self.assertEqual(res3["device"], "cpu (CUDA driver fallback)")
            self.assertIn("driver too old", mgr3.status()["cuda"].get("fallback_reason") or "")

            with self.assertRaises(RuntimeError):
                mgr3.run_gen({"n": 1, "device": "cuda"})

    def test_lora_retrain_resolve_device_probes_cuda_and_falls_back_on_auto(self):
        with mock.patch.object(torch.cuda, "is_available", return_value=True), \
             mock.patch.object(lora_retrain, "comfy_status", return_value="unreachable"), \
             mock.patch.object(torch, "zeros", side_effect=RuntimeError("CUDA driver too old")):
            dev, st = lora_retrain.resolve_device("auto")
            self.assertEqual(dev, "cpu")
            self.assertEqual(st, "unreachable")

    def test_lora_produce_direct_auto_device_cuda_fallback(self):
        from v3 import lora_produce as v3_lp

        with tempfile.TemporaryDirectory() as tmp:
            suite_dir = os.path.join(tmp, "suite")
            os.makedirs(suite_dir, exist_ok=True)
            scene_tags = ["blue eyes", "silver hair", "smile", "outdoors", "standing"]
            vocab = SPECIAL + GIVEN + scene_tags
            corpus = [
                {
                    "cast": "solo", "rating": "sfw", "stage": None,
                    "tags": ["silver hair", "blue eyes", "smile", "outdoors"],
                    "steps": [0, 0, 7, 2], "split": "keep",
                },
                {
                    "cast": "pair", "rating": "sfw", "stage": None,
                    "tags": ["silver hair", "blue eyes", "standing", "outdoors"],
                    "steps": [0, 0, 5, 2], "split": "keep",
                },
            ]
            from v3.lm import build_comp_tables
            comp_meta = build_comp_tables(vocab, corpus)
            with open(os.path.join(suite_dir, "corpus.json"), "w", encoding="utf-8") as fh:
                json.dump({"vocab": vocab, "comp_meta": comp_meta, "corpus": corpus}, fh)
            net = MultiLoRAGPT(len(vocab), comp_meta)
            torch.save({"model": net.state_dict(), "vocab": vocab, "comp_meta": comp_meta}, os.path.join(suite_dir, "best.pt"))
            critic_path = os.path.join(tmp, "critic.pt")
            c_vocab = ["<pad>"] + scene_tags
            c_meta = build_comp_tables(c_vocab)
            failure_ml._save_critic_checkpoint(
                failure_ml.InteractionCriticNet(len(c_vocab), c_meta),
                c_vocab, c_meta, {}, 2, critic_path,
            )

            orig_to = MultiLoRAGPT.to

            def fail_cuda_to(self_mod, *args, **kwargs):
                dev_arg = kwargs.get("device", args[0] if args else None)
                if str(dev_arg).startswith("cuda"):
                    raise RuntimeError("CUDA driver version is insufficient for CUDA runtime version")
                return orig_to(self_mod, *args, **kwargs)

            with mock.patch.object(torch.cuda, "is_available", return_value=True), \
                 mock.patch.object(torch.cuda, "is_bf16_supported", return_value=False), \
                 mock.patch.object(qwen_reranker, "comfy_is_busy", return_value=False), \
                 mock.patch.object(MultiLoRAGPT, "to", autospec=True, side_effect=fail_cuda_to):
                prod = MultiLoRAArmProducer(
                    random.Random(1), 0.3, 0.7, 0.6, 0.0, False,
                    device="auto", suite_dir=suite_dir, critic_path=critic_path,
                )
                self.assertEqual(prod.dev, "cpu")
                self.assertEqual(prod.device_label, v3_lp.CUDA_FALLBACK_DEVICE_LABEL)
                self.assertIn("CUDA driver version", prod.cuda_fallback_reason or "")

                with self.assertRaises(RuntimeError):
                    MultiLoRAArmProducer(
                        random.Random(1), 0.3, 0.7, 0.6, 0.0, False,
                        device="cuda", suite_dir=suite_dir, critic_path=critic_path,
                    )

    def test_readonly_copied_scripts_and_arbitrary_cwd_produce_zero_pyc(self):
        import stat

        with tempfile.TemporaryDirectory() as tmp:
            ro_root = os.path.join(tmp, "ro_install")
            ro_tools = os.path.join(ro_root, "tools")
            ro_exp = os.path.join(ro_root, "experiments")
            unrelated_cwd = os.path.join(tmp, "unrelated_cwd")
            app_data = os.path.join(tmp, "appdata")
            os.makedirs(unrelated_cwd, exist_ok=True)

            ignore_pyc = shutil.ignore_patterns("__pycache__", "*.pyc", "*.pyo", "poc")
            shutil.copytree(os.path.join(TOOLS, "v3"), os.path.join(ro_tools, "v3"), ignore=ignore_pyc)
            repo_exp = os.path.normpath(os.path.join(TOOLS, "..", "experiments"))
            for sub in ("multicast", "autoloop", "py"):
                src_sub = os.path.join(repo_exp, sub)
                if os.path.isdir(src_sub):
                    shutil.copytree(src_sub, os.path.join(ro_exp, sub), ignore=ignore_pyc)

            # Mark all files inside ro_root read-only
            for dirpath, _, filenames in os.walk(ro_root):
                for fn in filenames:
                    os.chmod(os.path.join(dirpath, fn), stat.S_IREAD)

            try:
                env = os.environ.copy()
                env.update({
                    "PYTHONNOUSERSITE": "1",
                    "PYTHONDONTWRITEBYTECODE": "1",
                    "PYTHONUTF8": "1",
                    "PYTHONPATH": os.pathsep.join([
                        ro_tools,
                        os.path.join(ro_exp, "multicast"),
                        os.path.join(ro_exp, "autoloop"),
                        os.path.join(ro_exp, "py"),
                    ]),
                    "COMFYVIEW_APP_DATA_DIR": app_data,
                    "COMFYVIEW_V3_DATA": os.path.join(app_data, "preference-lab", "v3"),
                })
                proc = subprocess.Popen(
                    [sys.executable, "-B", "-X", "utf8", "-u", "-W", "ignore", "-m", "v3.ml_worker", "--idle-unload-secs", "0"],
                    cwd=unrelated_cwd,
                    env=env,
                    stdin=subprocess.PIPE,
                    stdout=subprocess.PIPE,
                    stderr=subprocess.PIPE,
                    text=True,
                    encoding="utf-8",
                )
                reqs = "\n".join([
                    json.dumps({"jsonrpc": "2.0", "id": 1, "method": "ping"}),
                    json.dumps({"jsonrpc": "2.0", "id": 2, "method": "status"}),
                    json.dumps({"jsonrpc": "2.0", "id": 3, "method": "shutdown"}),
                ]) + "\n"
                out, err = proc.communicate(reqs, timeout=30)
                self.assertEqual(proc.returncode, 0, f"stderr={err}")
                frames = {f["id"]: f["result"] for f in (json.loads(ln) for ln in out.splitlines() if ln.strip()) if "id" in f}
                self.assertTrue(frames[1]["ok"])
                self.assertTrue(frames[2]["ok"])

                # Zero __pycache__ or .pyc anywhere inside ro_root
                found_pyc = []
                for dirpath, dirnames, filenames in os.walk(ro_root):
                    if "__pycache__" in dirnames:
                        found_pyc.append(os.path.join(dirpath, "__pycache__"))
                    for fn in filenames:
                        if fn.endswith((".pyc", ".pyo")):
                            found_pyc.append(os.path.join(dirpath, fn))
                self.assertEqual(found_pyc, [], f"Unexpected bytecode written in read-only tree: {found_pyc}")
            finally:
                for dirpath, _, filenames in os.walk(ro_root):
                    for fn in filenames:
                        try:
                            os.chmod(os.path.join(dirpath, fn), stat.S_IWRITE | stat.S_IREAD)
                        except OSError:
                            pass


class TestBundledFallbacksAndBaseSuite(unittest.TestCase):
    def test_danbooru_csv_and_base_suite_fallback_precedence(self):
        import genders
        from v3 import store as v3_store

        with tempfile.TemporaryDirectory() as tmp:
            app_data = os.path.join(tmp, "appdata")
            v3_data = os.path.join(app_data, "preference-lab", "v3")
            exe_dir = os.path.join(tmp, "install_exe")
            tools_dir = os.path.join(tmp, "tools")
            explicit_csv = os.path.join(tmp, "explicit.csv")
            env_csv = os.path.join(tmp, "env_bundled.csv")
            exe_ai_csv = os.path.join(exe_dir, "ai-composer", "tags", "danbooru.csv")
            exe_tags_csv = os.path.join(exe_dir, "tags", "danbooru.csv")
            app_ai_csv = os.path.join(app_data, "ai-composer", "tags", "danbooru.csv")
            tools_kb_csv = os.path.join(tools_dir, "v3", "kb", "danbooru.csv")
            user_csv = os.path.join(app_data, "tags", "danbooru.csv")

            sample_csv = "1girl,0,6000000,\nyuuka_(blue_archive),4,20000,\nblue_archive,3,300000,\n"
            for p in (explicit_csv, env_csv, exe_ai_csv, exe_tags_csv, app_ai_csv, tools_kb_csv):
                os.makedirs(os.path.dirname(p), exist_ok=True)
                with open(p, "w", encoding="utf-8") as fh:
                    fh.write(sample_csv)
            fake_exe = os.path.join(exe_dir, "comfyview-gpui.exe")
            os.makedirs(exe_dir, exist_ok=True)
            with open(fake_exe, "w", encoding="utf-8") as fh:
                fh.write("stub")

            base_env = {
                "APPDATA": tmp,
                "COMFYVIEW_APP_DATA_DIR": app_data,
                "COMFYVIEW_V3_DATA": v3_data,
                "COMFYVIEW_LEXICON_BIN": fake_exe,
                "COMFYVIEW_TOOLS_DIR": tools_dir,
                "COMFYVIEW_BUNDLED_DANBOORU_CSV": env_csv,
            }
            with mock.patch.dict(os.environ, base_env, clear=False):
                # Explicit fallback beats env when user copy is absent
                self.assertEqual(v3_store.resolve_danbooru_csv_path(explicit_csv), explicit_csv)
                # Env fallback beats exe_dir
                self.assertEqual(v3_store.resolve_danbooru_csv_path(), env_csv)
                os.remove(env_csv)
                # <exe_dir>/ai-composer/tags/danbooru.csv
                self.assertEqual(v3_store.resolve_danbooru_csv_path(), exe_ai_csv)
                # genders.danbooru_dict() transparently uses the fallback!
                cat, _ = genders.danbooru_dict()
                self.assertEqual(cat.get("yuuka (blue archive)"), 4)
                self.assertEqual(cat.get("blue archive"), 3)
                os.remove(exe_ai_csv)
                self.assertEqual(v3_store.resolve_danbooru_csv_path(), exe_tags_csv)
                os.remove(exe_tags_csv)
                self.assertEqual(v3_store.resolve_danbooru_csv_path(), app_ai_csv)
                os.remove(app_ai_csv)
                self.assertEqual(v3_store.resolve_danbooru_csv_path(), tools_kb_csv)
                # User copy under <app_data>/tags/danbooru.csv always wins
                os.makedirs(os.path.dirname(user_csv), exist_ok=True)
                with open(user_csv, "w", encoding="utf-8") as fh:
                    fh.write(sample_csv)
                self.assertEqual(v3_store.resolve_danbooru_csv_path(explicit_csv), user_csv)

            # Active suite resolution: user suite beats base_suite; falls back read-only to base_suite
            base_suite = os.path.join(exe_dir, "ai-composer", "base_suite")
            os.makedirs(base_suite, exist_ok=True)
            for fn in ("best.pt", "corpus.json"):
                with open(os.path.join(base_suite, fn), "w", encoding="utf-8") as fh:
                    fh.write("{}")
            with mock.patch.dict(os.environ, base_env, clear=False):
                resolved, is_base = v3_store.resolve_active_suite_dir()
                self.assertEqual(resolved, base_suite)
                self.assertTrue(is_base)

                user_suite = os.path.join(v3_data, "lm_lora_suite")
                os.makedirs(user_suite, exist_ok=True)
                for fn in ("best.pt", "corpus.json"):
                    with open(os.path.join(user_suite, fn), "w", encoding="utf-8") as fh:
                        fh.write("{}")
                resolved2, is_base2 = v3_store.resolve_active_suite_dir()
                self.assertEqual(resolved2, user_suite)
                self.assertFalse(is_base2)

    def test_base_suite_build_verify_and_tamper_rejection(self):
        from v3 import base_suite

        with tempfile.TemporaryDirectory() as tmp:
            csv_path = os.path.join(tmp, "danbooru.csv")
            csv_rows = [
                "1girl,0,6000000,",
                "1boy,0,2000000,",
                "solo,0,5000000,",
                "hetero,0,1000000,",
                "blue_eyes,0,500000,",
                "silver_hair,0,400000,",
                "long_hair,0,800000,",
                "smile,0,700000,",
                "school_uniform,0,600000,",
                "classroom,0,300000,",
                "outdoors,0,500000,",
                "standing,0,500000,",
                "indoors,0,500000,",
                "looking_at_viewer,0,700000,",
                "beard,0,50000,",
                "pubic_hair,0,100000,",
                "nude,0,200000,",
                "pussy,0,200000,",
                "bad_anatomy,0,10000,",
                "yuuka_(blue_archive),4,20000,",
                "blue_archive,3,300000,",
            ]
            with open(csv_path, "w", encoding="utf-8") as fh:
                fh.write("\n".join(csv_rows) + "\n")

            pool_path = os.path.join(tmp, "pool.jsonl")
            posts = []
            for i in range(12):
                posts.append({
                    "id": 100 + i,
                    "score": 100 - i,
                    "rating": "g" if i % 2 == 0 else "e",
                    "general": [
                        "1girl", "solo", "silver_hair", "blue_eyes", "long_hair", "smile",
                        "school_uniform" if i % 2 == 0 else "nude",
                        "classroom" if i % 2 == 0 else "pussy",
                        "pubic_hair" if i % 2 == 1 else "outdoors",
                        "bad_anatomy",  # objective defect must be stripped
                        "yuuka_(blue_archive)",  # category 4 must be stripped
                        "blue_archive",  # category 3 must be stripped
                    ],
                })
                posts.append({
                    "id": 200 + i,
                    "score": 90 - i,
                    "rating": "g" if i % 2 == 0 else "e",
                    "general": [
                        "1girl", "1boy", "hetero", "silver_hair", "blue_eyes", "beard",
                        "standing", "indoors", "looking_at_viewer", "smile",
                        "outdoors" if i % 2 == 0 else "nude",
                        "classroom" if i % 2 == 0 else "pussy",
                    ],
                })
            with open(pool_path, "w", encoding="utf-8") as fh:
                for p in posts:
                    fh.write(json.dumps(p) + "\n")

            out_dir = os.path.join(tmp, "base_suite")
            summary = base_suite.build_base_suite(
                out_dir=out_dir,
                pool_path=pool_path,
                danbooru_csv=csv_path,
                device="cpu",
                epochs=1,
                dim=24,
                layers=2,
                heads=2,
                rank=4,
                min_tag=1,
                min_danbooru=200,
            )
            self.assertEqual(summary["mode"], "base")

            # Verify passes cleanly
            v_report = base_suite.verify_base_suite(out_dir, danbooru_csv=csv_path)
            self.assertTrue(v_report["ok"])

            # Check vocab & corpus purity: objective defects and category 3/4 stripped, subjective tags kept
            with open(os.path.join(out_dir, "corpus.json"), encoding="utf-8") as fh:
                cdata = json.load(fh)
            self.assertNotIn("bad anatomy", cdata["vocab"])
            self.assertNotIn("yuuka (blue archive)", cdata["vocab"])
            self.assertNotIn("blue archive", cdata["vocab"])
            self.assertIn("beard", cdata["vocab"])
            self.assertIn("pubic hair", cdata["vocab"])
            splits = {L["split"] for L in cdata["corpus"]}
            self.assertEqual(splits, {"danbooru_plan"})
            casts = {L["cast"] for L in cdata["corpus"]}
            self.assertEqual(casts, {"solo", "pair"})

            # CLI verify succeeds
            proc_ok = subprocess.run(
                [sys.executable, "-X", "utf8", "-m", "v3.base_suite", "verify", "--suite", out_dir, "--danbooru-csv", csv_path],
                cwd=TOOLS,
                capture_output=True,
                text=True,
            )
            self.assertEqual(proc_ok.returncode, 0, f"stderr={proc_ok.stderr}")

            # Tamper 1: non-zero LoRA tensor
            tampered1 = os.path.join(tmp, "tamper_lora")
            shutil.copytree(out_dir, tampered1)
            ckpt = torch.load(os.path.join(tampered1, "best.pt"), map_location="cpu", weights_only=False)
            ckpt["model"]["loras.keep.out_B"].fill_(0.01)
            torch.save(ckpt, os.path.join(tampered1, "best.pt"))
            with self.assertRaises(ValueError):
                base_suite.verify_base_suite(tampered1, danbooru_csv=csv_path)

            # Tamper 2: leaked personal split row
            tampered2 = os.path.join(tmp, "tamper_split")
            shutil.copytree(out_dir, tampered2)
            with open(os.path.join(tampered2, "corpus.json"), encoding="utf-8") as fh:
                c2 = json.load(fh)
            c2["corpus"].append({**c2["corpus"][0], "split": "keep"})
            with open(os.path.join(tampered2, "corpus.json"), "w", encoding="utf-8") as fh:
                json.dump(c2, fh)
            with self.assertRaises(ValueError):
                base_suite.verify_base_suite(tampered2, danbooru_csv=csv_path)

            # Tamper 3: leaked character tag in danbooru_plan
            tampered3 = os.path.join(tmp, "tamper_char")
            shutil.copytree(out_dir, tampered3)
            with open(os.path.join(tampered3, "corpus.json"), encoding="utf-8") as fh:
                c3 = json.load(fh)
            c3["corpus"][0]["tags"].append("yuuka (blue archive)")
            with open(os.path.join(tampered3, "corpus.json"), "w", encoding="utf-8") as fh:
                json.dump(c3, fh)
            with self.assertRaises(ValueError):
                base_suite.verify_base_suite(tampered3, danbooru_csv=csv_path)

            # Tamper 4: non-zero policy weight
            tampered4 = os.path.join(tmp, "tamper_policy")
            shutil.copytree(out_dir, tampered4)
            with open(os.path.join(tampered4, "policy.json"), encoding="utf-8") as fh:
                p4 = json.load(fh)
            p4["exploit"]["w_keep"] = 0.25
            with open(os.path.join(tampered4, "policy.json"), "w", encoding="utf-8") as fh:
                json.dump(p4, fh)
            with self.assertRaises(ValueError):
                base_suite.verify_base_suite(tampered4, danbooru_csv=csv_path)

            # Tamper 5: wrong active_meta mode
            tampered5 = os.path.join(tmp, "tamper_meta")
            shutil.copytree(out_dir, tampered5)
            with open(os.path.join(tampered5, "active_meta.json"), "w", encoding="utf-8") as fh:
                json.dump({"mode": "personalized", "schema_version": 1}, fh)
            with self.assertRaises(ValueError):
                base_suite.verify_base_suite(tampered5, danbooru_csv=csv_path)

    def test_base_mode_cold_start_generation_and_readonly_isolation(self):
        import stat
        from v3 import base_suite, ml_worker, store as v3_store
        from v3.lora_produce import load_policy

        with tempfile.TemporaryDirectory() as tmp:
            app_data = os.path.join(tmp, "appdata")
            v3_data = os.path.join(app_data, "preference-lab", "v3")
            tags_ro = os.path.join(tmp, "bundled_tags")
            os.makedirs(tags_ro, exist_ok=True)
            csv_path = os.path.join(tags_ro, "danbooru.csv")
            csv_rows = [
                "1girl,0,6000000,",
                "1boy,0,2000000,",
                "solo,0,5000000,",
                "hetero,0,1000000,",
                "blue_eyes,0,500000,",
                "silver_hair,0,400000,",
                "long_hair,0,800000,",
                "smile,0,700000,",
                "school_uniform,0,600000,",
                "classroom,0,300000,",
                "outdoors,0,500000,",
                "standing,0,500000,",
                "indoors,0,500000,",
                "looking_at_viewer,0,700000,",
                "dress,0,600000,",
                "skirt,0,600000,",
                "hat,0,200000,",
                "beard,0,50000,",
                "pubic_hair,0,100000,",
                "bad_anatomy,0,10000,",
                "yuuka_(blue_archive),4,20000,",
                "blue_archive,3,300000,",
            ]
            with open(csv_path, "w", encoding="utf-8") as fh:
                fh.write("\n".join(csv_rows) + "\n")

            pool_path = os.path.join(tmp, "pool.jsonl")
            posts = []
            for i in range(10):
                posts.append({
                    "id": 300 + i,
                    "score": 100 - i,
                    "rating": "g",
                    "general": [
                        "1girl", "solo", "silver_hair", "blue_eyes", "long_hair",
                        "smile", "school_uniform", "classroom", "outdoors", "standing", "hat", "dress",
                    ],
                })
                posts.append({
                    "id": 400 + i,
                    "score": 90 - i,
                    "rating": "g",
                    "general": [
                        "1girl", "1boy", "hetero", "silver_hair", "blue_eyes", "beard",
                        "standing", "indoors", "looking_at_viewer", "smile", "skirt", "outdoors",
                    ],
                })
            with open(pool_path, "w", encoding="utf-8") as fh:
                for p in posts:
                    fh.write(json.dumps(p) + "\n")

            base_dir = os.path.join(tmp, "base_suite_ro")
            base_suite.build_base_suite(
                out_dir=base_dir,
                pool_path=pool_path,
                danbooru_csv=csv_path,
                device="cpu",
                epochs=1,
                dim=24,
                layers=2,
                heads=2,
                rank=4,
                min_tag=1,
                min_danbooru=200,
            )

            # Snapshot & mark base_suite read-only
            def _snap(root):
                out = {}
                for dp, _, fns in os.walk(root):
                    for fn in fns:
                        p = os.path.join(dp, fn)
                        st = os.stat(p)
                        out[os.path.relpath(p, root)] = (st.st_size, st.st_mtime_ns)
                return out

            for dp, _, fns in os.walk(base_dir):
                for fn in fns:
                    os.chmod(os.path.join(dp, fn), stat.S_IREAD)
            before_snap = _snap(base_dir)

            env_patch = {
                "APPDATA": tmp,
                "COMFYVIEW_APP_DATA_DIR": app_data,
                "COMFYVIEW_V3_DATA": v3_data,
                "COMFYVIEW_V3_DB": os.path.join(v3_data, "v3.sqlite"),
                "COMFYVIEW_BASE_SUITE_DIR": base_dir,
                "COMFYVIEW_BUNDLED_DANBOORU_CSV": csv_path,
            }
            try:
                with mock.patch.dict(os.environ, env_patch, clear=False), \
                     mock.patch.object(v3_store, "DB", os.path.join(v3_data, "v3.sqlite")):
                    # Direct MultiLoRAArmProducer check: no critic loaded, no author dislike bans, >2 tags
                    pol = load_policy(base_dir)
                    self.assertEqual(pol["explore_arms"], {})
                    prod = MultiLoRAArmProducer(
                        random.Random(7),
                        w_ts=0.0, w_keep=0.0, w_fail=0.0, w_ml_step=0.0,
                        use_ml_selector=True,
                        novel_bonus=0.0,
                        device="cpu",
                        suite_dir=base_dir,
                        critic_path=None,
                        state_path=os.path.join(v3_data, "lora_produce_state.json"),
                        policy=pol,
                        use_qwen_reranker="off",
                    )
                    self.assertTrue(prod.is_base_mode)
                    self.assertIsNone(prod.critic)
                    self.assertFalse(bool(prod.outside_mask.any()), "outside_mask must be all-False when mine_tags is empty")

                    solo_t = prod.one("solo", must=["pubic hair"], ban=[], anti_near=False)
                    self.assertIn("1girl", solo_t)
                    self.assertIn("solo", solo_t)
                    self.assertIn("pubic hair", solo_t, f"pubic hair must NOT be blocked by author is_disliked: {solo_t}")
                    self.assertGreater(len(solo_t), 4, f"Base Mode prompt truncated unexpectedly: {solo_t}")

                    pair_t = prod.one("pair", must=["beard", "bad anatomy"], ban=[], anti_near=False)
                    self.assertIn("1boy", pair_t)
                    self.assertIn("beard", pair_t, f"beard must NOT be blocked by author is_disliked: {pair_t}")
                    self.assertNotIn("bad anatomy", pair_t, f"objective defect must stay blocked: {pair_t}")
                    self.assertGreater(len(pair_t), 4, f"Base Mode pair prompt truncated: {pair_t}")

                    # User explicit ban STILL blocks subjective tags cleanly
                    banned_t = prod.one("pair", must=["beard"], ban=["beard"], anti_near=False)
                    self.assertNotIn("beard", banned_t)

                    # Named character tag in a skeleton must be stripped when character lock is absent
                    prod.by_cast["solo"][0]["tags"] = ["yuuka (blue archive)"] + list(prod.by_cast["solo"][0]["tags"])
                    prod.by_cast["solo"][0]["steps"] = [0] + list(prod.by_cast["solo"][0]["steps"])
                    prod._pool_cache.clear()
                    no_char_t = prod.one("solo", anti_near=False)
                    self.assertNotIn("yuuka (blue archive)", no_char_t)
                    prod.close()

                    # Resident ml_worker cold-start fallback (no suite_dir or critic_path passed!)
                    mgr = ml_worker.ModelManager(idle_unload_secs=0)
                    res = mgr.run_lora_produce({
                        "count": 4,
                        "pair_share": 0.5,
                        "explore": 0.25,
                        "device": "cpu",
                        "seed": 42,
                        "no_ledger": False,
                    })
                    self.assertEqual(res["count"], 4)
                    self.assertIsNone(mgr._lora_producer.critic)
                    for prompt in res["prompts"]:
                        tags = [t.strip() for t in prompt.split(",") if t.strip()]
                        self.assertGreater(len(tags), 4, f"Truncated ml_worker base prompt: {prompt}")
                        self.assertNotIn("yuuka (blue archive)", tags)
                    mgr.unload_vram()

                    # Mutable state written strictly under isolated %APPDATA%
                    self.assertTrue(os.path.isfile(os.path.join(v3_data, "lora_produce_state.json")))

                # Read-only base_suite untouched
                self.assertEqual(_snap(base_dir), before_snap)

                # Also smoke-test building from default bundled danbooru_base_seed.jsonl.gz
                seed_out = os.path.join(tmp, "seed_suite")
                seed_summary = base_suite.build_base_suite(
                    out_dir=seed_out,
                    danbooru_csv=csv_path,
                    device="cpu",
                    epochs=1,
                    max_posts=80,
                    dim=24,
                    layers=2,
                    heads=2,
                    rank=4,
                    min_tag=1,
                    min_danbooru=0,
                )
                self.assertTrue(seed_summary["verified"]["ok"])
            finally:
                for dp, _, fns in os.walk(base_dir):
                    for fn in fns:
                        try:
                            os.chmod(os.path.join(dp, fn), stat.S_IWRITE | stat.S_IREAD)
                        except OSError:
                            pass


def _write_test_png(path, keyword, value):
    import struct
    import zlib

    def _chunk(kind, data):
        crc = zlib.crc32(kind + data) & 0xFFFFFFFF
        return struct.pack(">I", len(data)) + kind + data + struct.pack(">I", crc)

    ihdr = _chunk(b"IHDR", struct.pack(">IIBBBBB", 1, 1, 8, 2, 0, 0, 0))
    txt = _chunk(b"tEXt", keyword.encode("latin-1") + b"\x00" + value.encode("utf-8"))
    idat = _chunk(b"IDAT", zlib.compress(b"\x00\x00\x00\x00", level=1))
    iend = _chunk(b"IEND", b"")
    with open(path, "wb") as fh:
        fh.write(b"\x89PNG\r\n\x1a\n" + ihdr + txt + idat + iend)


def _build_test_exif(parameters):
    import struct

    uc = b"ASCII\x00\x00\x00" + parameters.encode("ascii")
    # Header (8) + IFD0 count (2) + 1 entry (12) + next_ifd (4) = 26
    exif_ifd_off = 26
    uc_off = exif_ifd_off + 2 + 12 + 4
    out = bytearray()
    out += b"II" + struct.pack("<HI", 42, 8)
    out += struct.pack("<H", 1)
    out += struct.pack("<HHII", 0x8769, 4, 1, exif_ifd_off)
    out += struct.pack("<I", 0)
    out += struct.pack("<H", 1)
    out += struct.pack("<HHII", 0x9286, 7, len(uc), uc_off)
    out += struct.pack("<I", 0)
    out += uc
    return bytes(out)


def _write_test_jpeg_with_exif(path, parameters):
    import struct

    exif = b"Exif\x00\x00" + _build_test_exif(parameters)
    app1 = b"\xff\xe1" + struct.pack(">H", len(exif) + 2) + exif
    with open(path, "wb") as fh:
        fh.write(b"\xff\xd8" + app1 + b"\xff\xd9")


def _write_test_webp_with_exif(path, parameters):
    import struct

    exif = _build_test_exif(parameters)
    pad = b"\x00" if len(exif) % 2 == 1 else b""
    chunk = b"EXIF" + struct.pack("<I", len(exif)) + exif + pad
    riff = b"RIFF" + struct.pack("<I", 4 + len(chunk)) + b"WEBP" + chunk
    with open(path, "wb") as fh:
        fh.write(riff)


def _seed_cold_start_base_suite(tmp, base_dir, csv_path):
    from v3 import base_suite

    all_tags = [
        "1girl", "1boy", "solo", "hetero",
        "silver_hair", "blue_eyes", "long_hair", "short_hair", "blonde_hair", "red_eyes",
        "smile", "blush", "looking_at_viewer", "standing", "sitting", "outdoors", "indoors",
        "classroom", "school_uniform", "skirt", "shirt", "hat", "day", "night",
        # Distinct Keep cluster tags
        "ribbon", "white_dress", "flower", "garden", "sunlight", "park",
        # Distinct Trash cluster tags
        "rain", "dark", "umbrella", "crying", "alley", "shadow",
        # Neutral Pass / variety tags
        "window", "library", "book", "chair", "table", "cafe", "tea", "clouds",
    ]
    with open(csv_path, "w", encoding="utf-8") as fh:
        for t in all_tags:
            fh.write(f"{t},0,500000,\n")

    pool_path = os.path.join(tmp, "cold_pool.jsonl")
    rng = random.Random(2026)
    scene_pool = [t for t in all_tags if t not in ("1girl", "1boy", "solo", "hetero")]
    posts = []
    for i in range(40):
        picked = rng.sample(scene_pool, 10)
        posts.append({
            "id": 1000 + i,
            "score": 100 - i,
            "rating": "g",
            "general": ["1girl", "solo"] + picked,
        })
        picked_p = rng.sample(scene_pool, 10)
        posts.append({
            "id": 2000 + i,
            "score": 90 - i,
            "rating": "g",
            "general": ["1girl", "1boy", "hetero"] + picked_p,
        })
    with open(pool_path, "w", encoding="utf-8") as fh:
        for p in posts:
            fh.write(json.dumps(p) + "\n")

    base_suite.build_base_suite(
        out_dir=base_dir,
        pool_path=pool_path,
        danbooru_csv=csv_path,
        device="cpu",
        epochs=2,
        dim=24,
        layers=2,
        heads=2,
        rank=4,
        min_tag=1,
        min_danbooru=200,
    )


class TestColdStartUserRetraining(unittest.TestCase):
    def test_multiformat_v3_db_and_disk_metadata_without_requests_jsonl_or_preference_lab(self):
        # Legacy preference-lab.exe and requests_*.jsonl helpers must be removed
        self.assertFalse(hasattr(lora_retrain, "LABS"))
        self.assertFalse(hasattr(lora_retrain, "lab"))
        self.assertFalse(hasattr(lora_retrain, "export_library"))
        self.assertFalse(hasattr(lora_retrain, "latest_export"))
        self.assertNotIn("ComfyUI_windows_portable_nvidia", lora_retrain.OUTPUT)
        self.assertNotIn("ComfyUI_windows_portable_nvidia", lora_lm.OUTPUT)

        with tempfile.TemporaryDirectory() as tmp:
            v3_db = os.path.join(tmp, ".image_manager_v3.db")
            auth_dir = os.path.join(tmp, "AuthLibrary")
            os.makedirs(os.path.join(auth_dir, "_Keep"), exist_ok=True)
            os.makedirs(os.path.join(auth_dir, "_Trash"), exist_ok=True)

            # 1. Indexed in ComfyView SQLite v3 (`images INNER JOIN image_prompts`) under pre-move path
            moved_webp = os.path.join(auth_dir, "_Keep", "db_indexed.webp")
            with open(moved_webp, "wb") as fh:
                fh.write(b"not-valid-exif-relies-on-v3-db")
            with contextlib.closing(sqlite3.connect(v3_db)) as cdb:
                cdb.execute("CREATE TABLE images (id INTEGER PRIMARY KEY, path TEXT UNIQUE)")
                cdb.execute("CREATE TABLE image_prompts (image_id INTEGER PRIMARY KEY, prompt TEXT)")
                cdb.execute("INSERT INTO images(id, path) VALUES (1, ?)", (os.path.join(auth_dir, "db_indexed.webp"),))
                cdb.execute(
                    "INSERT INTO image_prompts(image_id, prompt) VALUES (1, ?)",
                    ("1girl, solo, silver_hair, blue_eyes, ribbon, white_dress, smile",),
                )
                cdb.commit()

            # 2. Unindexed PNG (A1111 tEXt)
            png_keep = os.path.join(auth_dir, "_Keep", "disk_a1111.png")
            _write_test_png(
                png_keep,
                "parameters",
                "1girl, solo, flower, garden, sunlight, smile\nNegative prompt: lowres\nSteps: 20",
            )

            # 3. Unindexed JPG (EXIF UserComment)
            jpg_trash = os.path.join(auth_dir, "_Trash", "disk_exif.jpg")
            _write_test_jpeg_with_exif(
                jpg_trash,
                "1girl, solo, rain, dark, umbrella, crying\nNegative prompt: bad\nSteps: 20",
            )

            # 4. Unindexed WebP (RIFF EXIF UserComment)
            webp_pass = os.path.join(auth_dir, "disk_pass.webp")
            _write_test_webp_with_exif(
                webp_pass,
                "1girl, solo, library, book, window, chair\nNegative prompt: bad\nSteps: 20",
            )

            v3_sqlite = os.path.join(tmp, "v3.sqlite")
            with connection(v3_sqlite) as con:
                folders = lora_retrain.discover_folders(con, scan_roots=[auth_dir])
                self.assertEqual(len(folders), 1)
                self.assertEqual(folders[0]["n_keep"], 2)
                self.assertEqual(folders[0]["n_trash"], 1)
                self.assertEqual(folders[0]["n_root"], 1)

                lora_retrain.mark_folder(auth_dir, True, con=con, scan_roots=[auth_dir])
                pmap = lora_retrain.read_comfyview_prompts(comfy_db=v3_db)
                recs = lora_retrain._scan_folder_verdicts(con, folders, pmap)
                by_verdict = collections.Counter(r["verdict"] for r in recs)
                self.assertEqual(by_verdict["keep"], 2, f"recs={recs}")
                self.assertEqual(by_verdict["trash"], 1, f"recs={recs}")
                self.assertEqual(by_verdict["pass"], 1, f"recs={recs}")

    def test_zero_curated_samples_raises_actionable_invalid_params_error(self):
        with tempfile.TemporaryDirectory() as tmp:
            app_data = os.path.join(tmp, "appdata")
            v3_data = os.path.join(app_data, "preference-lab", "v3")
            base_dir = os.path.join(tmp, "base_suite")
            csv_path = os.path.join(tmp, "danbooru.csv")
            empty_root = os.path.join(tmp, "empty_root")
            os.makedirs(empty_root, exist_ok=True)
            _seed_cold_start_base_suite(tmp, base_dir, csv_path)

            env_patch = {
                "APPDATA": tmp,
                "COMFYVIEW_APP_DATA_DIR": app_data,
                "COMFYVIEW_V3_DATA": v3_data,
                "COMFYVIEW_V3_DB": os.path.join(v3_data, "v3.sqlite"),
                "COMFYVIEW_BASE_SUITE_DIR": base_dir,
                "COMFYVIEW_BUNDLED_DANBOORU_CSV": csv_path,
            }
            with mock.patch.dict(os.environ, env_patch, clear=False), \
                 mock.patch.object(store, "DB", os.path.join(v3_data, "v3.sqlite")):
                mgr = ml_worker.ModelManager(idle_unload_secs=0)
                with self.assertRaises(ml_worker.InvalidParamsError) as ctx:
                    mgr.run_lora_retrain({
                        "action": "train",
                        "device": "cpu",
                        "scan_roots": [empty_root],
                        "sim_n": 10,
                    })
                msg = str(ctx.exception).lower()
                self.assertIn("_keep", msg)
                self.assertTrue("curated" in msg or "checked" in msg, f"unexpected error: {ctx.exception}")

    def test_keep_only_partial_split_cold_start_promotes_without_mutating_base_suite(self):
        import stat
        from v3.lora_produce import load_policy

        with tempfile.TemporaryDirectory() as tmp:
            app_data = os.path.join(tmp, "appdata")
            v3_data = os.path.join(app_data, "preference-lab", "v3")
            base_dir = os.path.join(tmp, "base_suite_ro")
            csv_path = os.path.join(tmp, "danbooru.csv")
            auth_dir = os.path.join(tmp, "UserKeepOnly")
            os.makedirs(os.path.join(auth_dir, "_Keep"), exist_ok=True)
            _seed_cold_start_base_suite(tmp, base_dir, csv_path)

            keep_prompts = [
                "1girl, solo, silver hair, blue eyes, ribbon, white dress, flower, garden, smile",
                "1girl, solo, long hair, blue eyes, ribbon, white dress, sunlight, park, smile",
                "1girl, solo, blonde hair, blue eyes, ribbon, white dress, flower, outdoors, smile",
                "1girl, solo, silver hair, long hair, ribbon, white dress, garden, sunlight, blush",
                "1girl, solo, short hair, blue eyes, ribbon, white dress, flower, park, standing",
                "1girl, solo, blonde hair, long hair, ribbon, white dress, garden, outdoors, smile",
            ]
            for i, p in enumerate(keep_prompts):
                if i % 3 == 0:
                    _write_test_png(os.path.join(auth_dir, "_Keep", f"k{i}.png"), "parameters", p + "\nSteps: 20")
                elif i % 3 == 1:
                    _write_test_jpeg_with_exif(os.path.join(auth_dir, "_Keep", f"k{i}.jpg"), p + "\nSteps: 20")
                else:
                    _write_test_webp_with_exif(os.path.join(auth_dir, "_Keep", f"k{i}.webp"), p + "\nSteps: 20")

            def _snap(root):
                out = {}
                for dp, _, fns in os.walk(root):
                    for fn in fns:
                        fp = os.path.join(dp, fn)
                        st = os.stat(fp)
                        out[os.path.relpath(fp, root)] = (st.st_size, st.st_mtime_ns)
                return out

            for dp, _, fns in os.walk(base_dir):
                for fn in fns:
                    os.chmod(os.path.join(dp, fn), stat.S_IREAD)
            before_snap = _snap(base_dir)

            db_file = os.path.join(v3_data, "v3.sqlite")
            env_patch = {
                "APPDATA": tmp,
                "COMFYVIEW_APP_DATA_DIR": app_data,
                "COMFYVIEW_V3_DATA": v3_data,
                "COMFYVIEW_V3_DB": db_file,
                "COMFYVIEW_BASE_SUITE_DIR": base_dir,
                "COMFYVIEW_BUNDLED_DANBOORU_CSV": csv_path,
            }
            try:
                with mock.patch.dict(os.environ, env_patch, clear=False), \
                     mock.patch.object(store, "DB", db_file):
                    with connection(db_file) as con:
                        lora_retrain.mark_folder(auth_dir, True, con=con, scan_roots=[auth_dir])
                        res = lora_retrain.train_run(
                            device="cpu",
                            scan_roots=[auth_dir],
                            con=con,
                            sim_n=20,
                        )
                    self.assertEqual(res["status"], "promoted", f"unexpected rejection: {res}")
                    self.assertIsNone(res["snapshot_dir"], "no prev_* backup should exist when promoting first user suite from Base Mode")
                    self.assertTrue(res["metrics"]["dpo"]["skipped"])
                    self.assertTrue(res["metrics"]["critic"]["skipped"])
                    self.assertEqual(res["metrics"]["trained_loras"], ["keep"])
                    self.assertTrue(res["metrics"]["skipped_splits"]["ts"]["skipped"])
                    self.assertTrue(res["metrics"]["skipped_splits"]["fail"]["skipped"])

                    user_suite = os.path.join(v3_data, "lm_lora_suite")
                    self.assertTrue(os.path.isfile(os.path.join(user_suite, "best.pt")))
                    self.assertTrue(os.path.isfile(os.path.join(user_suite, "active_meta.json")))
                    self.assertFalse(os.path.exists(os.path.join(v3_data, "kb", "failure_ml.pt")))

                    with open(os.path.join(user_suite, "active_meta.json"), encoding="utf-8") as fh:
                        meta = json.load(fh)
                    self.assertEqual(meta["mode"], "personalized")
                    self.assertEqual(meta["schema_version"], 1)
                    self.assertEqual(meta["loras"], ["keep"])
                    self.assertTrue(meta.get("at"))

                    pol = load_policy(user_suite)
                    self.assertEqual(pol["exploit"]["w_ts"], 0.0)
                    self.assertGreater(pol["exploit"]["w_keep"], 0.0)
                    self.assertEqual(pol["exploit"]["w_fail"], 0.0)
                    self.assertEqual(pol["exploit"]["w_ml_step"], 0.0)

                    # Skipped LoRAs must remain exact zeros
                    ckpt = torch.load(os.path.join(user_suite, "best.pt"), map_location="cpu", weights_only=False)
                    for sp in ("ts", "fail"):
                        for k, v in ckpt["model"].items():
                            if k.startswith(f"loras.{sp}."):
                                self.assertEqual(float(v.abs().max()), 0.0, f"skipped {sp} tensor {k} is non-zero")

                self.assertEqual(_snap(base_dir), before_snap, "read-only base_suite was mutated!")
            finally:
                for dp, _, fns in os.walk(base_dir):
                    for fn in fns:
                        try:
                            os.chmod(os.path.join(dp, fn), stat.S_IWRITE | stat.S_IREAD)
                        except OSError:
                            pass

    def test_keep_trash_pass_dpo_and_user_critic_promote_and_shift_produce_outputs(self):
        import stat
        from v3.lora_produce import load_policy

        with tempfile.TemporaryDirectory() as tmp:
            app_data = os.path.join(tmp, "appdata")
            v3_data = os.path.join(app_data, "preference-lab", "v3")
            base_dir = os.path.join(tmp, "base_suite_ro")
            csv_path = os.path.join(tmp, "danbooru.csv")
            curated = os.path.join(tmp, "UserFullBatch")
            os.makedirs(os.path.join(curated, "_Keep"), exist_ok=True)
            os.makedirs(os.path.join(curated, "_Trash"), exist_ok=True)
            _seed_cold_start_base_suite(tmp, base_dir, csv_path)

            # 10 Keep, 10 Trash, 14 Pass (meets DPO >= 12 and Critic keep>=8, trash>=8, total>=20)
            kept_targets = {"ribbon", "white dress", "flower", "garden", "sunlight"}
            trash_targets = {"rain", "dark", "umbrella", "crying", "alley"}

            hair_opts = ["silver hair", "blonde hair", "long hair", "short hair"]
            for i in range(10):
                h = hair_opts[i % len(hair_opts)]
                kp = f"1girl, solo, {h}, blue eyes, ribbon, white dress, flower, garden, sunlight, smile"
                _write_test_png(os.path.join(curated, "_Keep", f"k{i}.png"), "parameters", kp + "\nSteps: 20")
                tr = f"1girl, solo, {h}, red eyes, rain, dark, umbrella, crying, alley, shadow"
                _write_test_jpeg_with_exif(os.path.join(curated, "_Trash", f"t{i}.jpg"), tr + "\nSteps: 20")
            for i in range(14):
                h = hair_opts[i % len(hair_opts)]
                ps = f"1girl, solo, {h}, indoors, library, book, chair, table, window, cafe"
                _write_test_webp_with_exif(os.path.join(curated, f"p{i}.webp"), ps + "\nSteps: 20")

            def _snap(root):
                out = {}
                for dp, _, fns in os.walk(root):
                    for fn in fns:
                        fp = os.path.join(dp, fn)
                        st = os.stat(fp)
                        out[os.path.relpath(fp, root)] = (st.st_size, st.st_mtime_ns)
                return out

            for dp, _, fns in os.walk(base_dir):
                for fn in fns:
                    os.chmod(os.path.join(dp, fn), stat.S_IREAD)
            before_snap = _snap(base_dir)

            db_file = os.path.join(v3_data, "v3.sqlite")
            env_patch = {
                "APPDATA": tmp,
                "COMFYVIEW_APP_DATA_DIR": app_data,
                "COMFYVIEW_V3_DATA": v3_data,
                "COMFYVIEW_V3_DB": db_file,
                "COMFYVIEW_BASE_SUITE_DIR": base_dir,
                "COMFYVIEW_BUNDLED_DANBOORU_CSV": csv_path,
            }
            try:
                with mock.patch.dict(os.environ, env_patch, clear=False), \
                     mock.patch.object(store, "DB", db_file):
                    mgr = ml_worker.ModelManager(idle_unload_secs=0)

                    # Measure Base Mode tag distribution before retraining
                    base_out = mgr.run_lora_produce({
                        "count": 30,
                        "pair_share": 0.0,
                        "explore": 0.0,
                        "anti_near": False,
                        "device": "cpu",
                        "seed": 123,
                        "no_ledger": True,
                    })

                    with connection(db_file) as con:
                        lora_retrain.mark_folder(curated, True, con=con, scan_roots=[curated])

                    res = mgr.run_lora_retrain({
                        "action": "train",
                        "device": "cpu",
                        "scan_roots": [curated],
                        "sim_n": 20,
                    })
                    self.assertEqual(res["status"], "promoted", f"unexpected rejection: {res}")
                    self.assertEqual(res["metrics"]["trained_loras"], ["keep", "fail"])
                    self.assertFalse(res["metrics"]["dpo"]["skipped"], f"expected DPO to run: {res['metrics']['dpo']}")
                    self.assertFalse(res["metrics"]["critic"].get("skipped", False), f"expected user critic to train: {res['metrics']['critic']}")

                    user_suite = os.path.join(v3_data, "lm_lora_suite")
                    user_critic = os.path.join(v3_data, "kb", "failure_ml.pt")
                    self.assertTrue(os.path.isfile(user_critic))
                    pol = load_policy(user_suite)
                    self.assertEqual(pol["exploit"]["w_ts"], 0.0)
                    self.assertGreater(pol["exploit"]["w_keep"], 0.0)
                    self.assertGreater(pol["exploit"]["w_fail"], 0.0)
                    self.assertGreater(pol["exploit"]["w_ml_step"], 0.0)

                    # Measure Personalized Multi-LoRA tag distribution after retraining
                    pers_out = mgr.run_lora_produce({
                        "count": 30,
                        "pair_share": 0.0,
                        "explore": 0.0,
                        "anti_near": False,
                        "device": "cpu",
                        "seed": 123,
                        "no_ledger": True,
                    })
                    mgr.unload_vram()

                    def _count_hits(prompts, target_set):
                        return sum(
                            1
                            for p in prompts
                            for t in (x.strip() for x in p.split(","))
                            if t in target_set
                        )

                    base_keep_hits = _count_hits(base_out["prompts"], kept_targets)
                    pers_keep_hits = _count_hits(pers_out["prompts"], kept_targets)
                    base_trash_hits = _count_hits(base_out["prompts"], trash_targets)
                    pers_trash_hits = _count_hits(pers_out["prompts"], trash_targets)

                    self.assertGreater(
                        pers_keep_hits,
                        base_keep_hits,
                        f"expected kept tags to increase after retraining: base={base_keep_hits}, pers={pers_keep_hits}",
                    )
                    self.assertLessEqual(
                        pers_trash_hits,
                        base_trash_hits,
                        f"expected trashed tags not to increase after retraining: base={base_trash_hits}, pers={pers_trash_hits}",
                    )

                self.assertEqual(_snap(base_dir), before_snap, "read-only base_suite was mutated!")
            finally:
                for dp, _, fns in os.walk(base_dir):
                    for fn in fns:
                        try:
                            os.chmod(os.path.join(dp, fn), stat.S_IWRITE | stat.S_IREAD)
                        except OSError:
                            pass

    def test_reset_to_base_unloads_vram_first_archives_and_rolls_back_without_orphan_dir(self):
        from v3 import lora_retrain
        from v3.ml_worker import ModelManager
        from v3.store import connection

        with tempfile.TemporaryDirectory() as tmp:
            v3_data = os.path.join(tmp, "v3_data")
            suite_dir = os.path.join(v3_data, "lm_lora_suite")
            kb_dir = os.path.join(v3_data, "kb")
            base_dir = os.path.join(tmp, "base_suite")
            os.makedirs(suite_dir, exist_ok=True)
            os.makedirs(kb_dir, exist_ok=True)
            os.makedirs(base_dir, exist_ok=True)

            with open(os.path.join(base_dir, "best.pt"), "w", encoding="utf-8") as fh:
                fh.write("base_best")
            with open(os.path.join(base_dir, "corpus.json"), "w", encoding="utf-8") as fh:
                fh.write('{"vocab":["1girl","solo"],"corpus":[]}')
            with open(os.path.join(base_dir, "policy.json"), "w", encoding="utf-8") as fh:
                fh.write('{"exploit":{"w_ts":0.0,"w_keep":0.0,"w_fail":0.0,"w_ml_step":0.0,"novel_bonus":0.0},"explore_arms":{},"arm_stats":{}}')
            with open(os.path.join(base_dir, "active_meta.json"), "w", encoding="utf-8") as fh:
                fh.write('{"mode":"base","schema_version":1,"label":"Danbooru Base (Taste-Free)"}')

            # Rejects in pure Base Mode
            with self.assertRaises(ValueError):
                lora_retrain.reset_to_base(
                    suite_dir=suite_dir,
                    critic_path=os.path.join(kb_dir, "failure_ml.pt"),
                    reranker_path=os.path.join(kb_dir, "qwen_reranker.pt"),
                    base_suite_dir=base_dir,
                    data_dir=v3_data,
                )

            # Seed personalized suite + kb + produce state
            for fname, val in (
                ("best.pt", "user_best"),
                ("corpus.json", '{"vocab":["1girl"],"v":2}'),
                ("lora_keep.pt", "user_keep"),
                ("policy.json", '{"exploit":{"w_keep":0.7}}'),
                ("active_meta.json", '{"mode":"personalized","at":"2026-12-11 11:00","loras":["keep"]}'),
            ):
                with open(os.path.join(suite_dir, fname), "w", encoding="utf-8") as fh:
                    fh.write(val)
            critic_path = os.path.join(kb_dir, "failure_ml.pt")
            reranker_path = os.path.join(kb_dir, "qwen_reranker.pt")
            state_path = os.path.join(v3_data, "lora_produce_state.json")
            with open(critic_path, "w", encoding="utf-8") as fh:
                fh.write("user_critic")
            with open(reranker_path, "w", encoding="utf-8") as fh:
                fh.write("user_reranker")
            with open(state_path, "w", encoding="utf-8") as fh:
                fh.write('{"recent":[]}')

            # Verify ModelManager unloads VRAM STRICTLY BEFORE deleting best.pt
            env_patch = {
                "COMFYVIEW_V3_DATA": v3_data,
                "COMFYVIEW_V3_DB": os.path.join(v3_data, "v3.sqlite"),
                "COMFYVIEW_BASE_SUITE_DIR": base_dir,
                "COMFYVIEW_FAILURE_ML_PATH": critic_path,
                "COMFYVIEW_QWEN_RERANKER_PATH": reranker_path,
            }
            observed = []
            mgr = ModelManager(idle_unload_secs=0)
            orig_unload = mgr.unload_vram

            def tracked_unload():
                observed.append(("unload_vram", os.path.isfile(os.path.join(suite_dir, "best.pt"))))
                return orig_unload()

            with mock.patch.dict(os.environ, env_patch, clear=False), mock.patch.object(
                mgr, "unload_vram", side_effect=tracked_unload
            ):
                res = mgr.run_lora_retrain({"action": "reset_to_base"})
                self.assertEqual(res["status"], "reset_to_base")
                snap_name = res["snapshot"]
                self.assertTrue(snap_name.startswith("prev_before_reset_"))
                self.assertEqual(
                    observed,
                    [("unload_vram", True)],
                    f"unload_vram must execute before best.pt is removed: {observed}",
                )
                self.assertFalse(os.path.exists(os.path.join(suite_dir, "best.pt")))
                self.assertFalse(os.path.exists(critic_path))
                self.assertFalse(os.path.exists(reranker_path))
                self.assertFalse(os.path.exists(state_path))

                # Folders report Base Mode and list prev_before_reset_*
                fd = mgr.run_lora_retrain({"action": "folders"})
                self.assertEqual(fd["active_model"].get("mode"), "base")
                self.assertTrue(any(s["name"] == snap_name for s in fd["snapshots"]))
                self.assertEqual(fd["history"][0]["status"], "reset_to_base")

                # Rollback from pure Base Mode skips empty prev_before_rollback_* directory
                observed.clear()
                rb = mgr.run_lora_retrain({"action": "rollback", "snapshot": snap_name})
                self.assertEqual(rb["status"], "rolled_back")
                self.assertEqual(rb["backup"], "")
                self.assertEqual(observed, [("unload_vram", False)])
                orphans = [d for d in os.listdir(suite_dir) if d.startswith("prev_before_rollback_")]
                self.assertEqual(orphans, [], f"unexpected orphan rollback dirs: {orphans}")
                with open(os.path.join(suite_dir, "best.pt"), encoding="utf-8") as fh:
                    self.assertEqual(fh.read(), "user_best")
                with open(critic_path, encoding="utf-8") as fh:
                    self.assertEqual(fh.read(), "user_critic")
                with open(reranker_path, encoding="utf-8") as fh:
                    self.assertEqual(fh.read(), "user_reranker")

                with connection(os.path.join(v3_data, "v3.sqlite")) as con:
                    statuses = [r[0] for r in con.execute("SELECT status FROM retrain_history ORDER BY created_at DESC")]
                self.assertIn("reset_to_base", statuses)
                self.assertIn("rollback", statuses)

    def test_round2_incremental_retrain_stays_user_only_critic_and_enforces_thresholds(self):
        from v3 import risk as risk_mod

        with tempfile.TemporaryDirectory() as tmp:
            app_data = os.path.join(tmp, "appdata")
            v3_data = os.path.join(app_data, "preference-lab", "v3")
            base_dir = os.path.join(tmp, "base_suite_ro")
            csv_path = os.path.join(tmp, "danbooru.csv")
            curated = os.path.join(tmp, "UserCurated")
            keep_only = os.path.join(tmp, "UserKeepOnly")
            os.makedirs(os.path.join(curated, "_Keep"), exist_ok=True)
            os.makedirs(os.path.join(curated, "_Trash"), exist_ok=True)
            os.makedirs(os.path.join(keep_only, "_Keep"), exist_ok=True)
            _seed_cold_start_base_suite(tmp, base_dir, csv_path)

            hair_opts = ["silver hair", "blonde hair", "long hair", "short hair"]
            for i in range(10):
                h = hair_opts[i % len(hair_opts)]
                kp = f"1girl, solo, {h}, blue eyes, ribbon, white dress, flower, garden, sunlight, smile"
                _write_test_png(os.path.join(curated, "_Keep", f"k{i}.png"), "parameters", kp + "\nSteps: 20")
                tr = f"1girl, solo, {h}, red eyes, rain, dark, umbrella, crying, alley, shadow"
                _write_test_jpeg_with_exif(os.path.join(curated, "_Trash", f"t{i}.jpg"), tr + "\nSteps: 20")
            for i in range(14):
                h = hair_opts[i % len(hair_opts)]
                ps = f"1girl, solo, {h}, indoors, library, book, chair, table, window, cafe"
                _write_test_webp_with_exif(os.path.join(curated, f"p{i}.webp"), ps + "\nSteps: 20")
            for i in range(6):
                h = hair_opts[i % len(hair_opts)]
                kp = f"1girl, solo, {h}, blue eyes, ribbon, white dress, flower, park, smile"
                _write_test_png(os.path.join(keep_only, "_Keep", f"ko{i}.png"), "parameters", kp + "\nSteps: 20")

            db_file = os.path.join(v3_data, "v3.sqlite")
            env_patch = {
                "APPDATA": tmp,
                "COMFYVIEW_APP_DATA_DIR": app_data,
                "COMFYVIEW_V3_DATA": v3_data,
                "COMFYVIEW_V3_DB": db_file,
                "COMFYVIEW_BASE_SUITE_DIR": base_dir,
                "COMFYVIEW_BUNDLED_DANBOORU_CSV": csv_path,
            }

            def _forbid_legacy_anchor(*_a, **_kw):
                raise AssertionError("Legacy Risk/PairRisk anchor must NOT be loaded in user-only mode")

            with mock.patch.dict(os.environ, env_patch, clear=False), \
                 mock.patch.object(store, "DB", db_file), \
                 mock.patch.object(risk_mod, "Risk", side_effect=_forbid_legacy_anchor), \
                 mock.patch.object(risk_mod, "PairRisk", side_effect=_forbid_legacy_anchor):
                with connection(db_file) as con:
                    # Seed legacy week1 rows into v3.sqlite to prove Round 2 personalized mode ignores them!
                    with batch(con):
                        for wi in range(25):
                            rid = store.add_render(
                                con,
                                f"1girl, solo, legacy_tag_{wi}, smile, dress",
                                wi + 1,
                                "week1",
                                "week1:solo",
                                None,
                                "solo",
                                os.path.join(tmp, f"w1_{wi}.png"),
                            )
                            store.set_label(con, rid, "judge", "pass")
                            store.set_label(con, rid, "user:batch", "trash" if wi % 2 == 0 else "keep")

                    lora_retrain.mark_folder(curated, True, con=con, scan_roots=[curated])

                    # Round 1: cold-start from Base Mode -> promotes personalized suite + user critic
                    r1 = lora_retrain.train_run(
                        device="cpu",
                        scan_roots=[curated],
                        con=con,
                        sim_n=20,
                    )
                    self.assertEqual(r1["status"], "promoted", f"Round 1 unexpected rejection: {r1}")
                    self.assertTrue(r1["metrics"]["critic"].get("user_only"))
                    self.assertEqual(r1["metrics"]["critic"].get("n_rows"), 34)

                    # Round 2: incremental retrain AFTER Round 1 wrote CRITIC_PATH and personalized active_meta.json
                    # Must STILL stay user_only_critic=True (0 legacy week1 rows, 0 Risk/PairRisk anchors)
                    r2 = lora_retrain.train_run(
                        device="cpu",
                        scan_roots=[curated],
                        con=con,
                        sim_n=20,
                        fresh=True,
                        force=True,
                    )
                    self.assertTrue(
                        r2["metrics"]["critic"].get("user_only"),
                        f"Round 2 flipped out of user_only critic mode: {r2['metrics']['critic']}",
                    )
                    self.assertEqual(
                        r2["metrics"]["critic"].get("n_rows"),
                        34,
                        f"Round 2 pulled legacy week1 rows into critic: {r2['metrics']['critic']}",
                    )

                    # Round 3: sub-threshold user rows (only 6 keep, 0 trash) on personalized suite
                    # Must enforce user critic threshold and skip critic instead of training on week1
                    lora_retrain.mark_folder(curated, False, con=con, scan_roots=[curated, keep_only])
                    lora_retrain.mark_folder(keep_only, True, con=con, scan_roots=[curated, keep_only])
                    r3 = lora_retrain.train_run(
                        device="cpu",
                        scan_roots=[keep_only],
                        con=con,
                        sim_n=20,
                        fresh=True,
                    )
                    self.assertTrue(
                        r3["metrics"]["critic"].get("skipped"),
                        f"Round 3 sub-threshold personalized retrain must skip critic: {r3['metrics']['critic']}",
                    )

    def test_calibrate_policy_forces_zero_w_ts_when_ts_not_trained(self):
        with tempfile.TemporaryDirectory() as tmp:
            suite_dir = os.path.join(tmp, "suite")
            os.makedirs(suite_dir, exist_ok=True)
            with open(os.path.join(suite_dir, "policy.json"), "w", encoding="utf-8") as fh:
                json.dump(
                    {
                        "exploit": {
                            "w_ts": 0.35,
                            "w_keep": 0.65,
                            "w_fail": 0.6,
                            "w_ml_step": 0.8,
                            "novel_bonus": 1.4,
                        },
                        "explore_arms": {
                            "explore_ts": {
                                "w_ts": 0.7,
                                "w_keep": 0.3,
                                "w_fail": 0.6,
                                "w_ml_step": 0.8,
                                "novel_bonus": 1.8,
                            },
                            "explore_novel": {
                                "w_ts": 0.4,
                                "w_keep": 0.6,
                                "w_fail": 0.6,
                                "w_ml_step": 0.8,
                                "novel_bonus": 2.4,
                            },
                        },
                        "arm_stats": {
                            "exploit": {"n": 0, "k": 0},
                            "explore_ts": {"n": 0, "k": 0},
                            "explore_novel": {"n": 0, "k": 0},
                        },
                    },
                    fh,
                )
            db_file = os.path.join(tmp, "v3.sqlite")
            with connection(db_file) as con:
                pol_no_ts = lora_retrain.calibrate_policy(
                    con,
                    suite_dir,
                    folder_records=[],
                    vocab_set={"1girl", "solo", "smile"},
                    trained_loras=["keep", "fail"],
                    starting_from_base=False,
                    critic_active=True,
                )
                self.assertEqual(pol_no_ts["exploit"]["w_ts"], 0.0)
                for arm_name, arm_cfg in pol_no_ts["explore_arms"].items():
                    self.assertEqual(
                        arm_cfg["w_ts"],
                        0.0,
                        f"explore arm `{arm_name}` leaked non-zero w_ts when ts was not trained: {arm_cfg}",
                    )

                pol_with_ts = lora_retrain.calibrate_policy(
                    con,
                    suite_dir,
                    folder_records=[],
                    vocab_set={"1girl", "solo", "smile"},
                    trained_loras=["ts", "keep"],
                    starting_from_base=False,
                    critic_active=False,
                )
                self.assertGreater(pol_with_ts["exploit"]["w_ts"], 0.0)
                self.assertEqual(pol_with_ts["exploit"]["w_ml_step"], 0.0)

    def test_base_suite_allows_furry_words_while_retaining_objective_filters(self):
        from v3 import base_suite

        cat = {"hatsune miku": 4, "vocaloid": 3, "furry": 0, "anthro": 0, "futanari": 0}
        for allowed_tag in ("furry", "furry female", "anthro", "futanari"):
            self.assertTrue(
                base_suite._is_objective_danbooru_tag(allowed_tag, cat),
                f"base_suite must NOT reject subjective tag `{allowed_tag}`",
            )
        for blocked_tag in (
            "bad anatomy",
            "extra arms",
            "lowres",
            "watermark",
            "sketch",
            "hatsune miku",
            "vocaloid",
            "school uniform (cosplay)",
            "qr code",
            "censored",
        ):
            self.assertFalse(
                base_suite._is_objective_danbooru_tag(blocked_tag, cat),
                f"base_suite must still filter objective/structural/safety tag `{blocked_tag}`",
            )

        with tempfile.TemporaryDirectory() as tmp:
            pool_path = os.path.join(tmp, "furry_pool.jsonl")
            out_dir = os.path.join(tmp, "furry_base_suite")
            posts = [
                {
                    "id": 100 + i,
                    "score": 100 - i,
                    "general": [
                        "1girl",
                        "solo",
                        "furry",
                        "anthro",
                        "silver_hair",
                        "blue_eyes",
                        "white_dress",
                        "smile",
                        "outdoors",
                    ],
                }
                for i in range(6)
            ] + [
                {
                    "id": 200 + i,
                    "score": 90 - i,
                    "general": [
                        "1girl",
                        "1boy",
                        "futanari",
                        "long_hair",
                        "blue_eyes",
                        "ribbon",
                        "smile",
                        "indoors",
                        "window",
                    ],
                }
                for i in range(6)
            ]
            with open(pool_path, "w", encoding="utf-8") as fh:
                for p in posts:
                    fh.write(json.dumps(p) + "\n")

            res = base_suite.build_base_suite(
                out_dir=out_dir,
                pool_path=pool_path,
                danbooru_csv=None,
                device="cpu",
                epochs=1,
                dim=32,
                layers=2,
                heads=2,
                rank=4,
                min_tag=2,
                min_danbooru=0,
                plan_per_bucket=6,
                batch_size=8,
            )
            self.assertTrue(res["verified"]["ok"])
            with open(os.path.join(out_dir, "corpus.json"), encoding="utf-8") as fh:
                cdata = json.load(fh)
            vocab = set(cdata["vocab"])
            for expected in ("furry", "anthro", "futanari"):
                self.assertIn(expected, vocab, f"`{expected}` should survive into Base Suite vocab")

    def test_base_and_personalized_produce_skip_legacy_week1_auto_rules(self):
        import finalize as finalize_mod
        from v3 import lora_produce
        from v3.lora_produce import MultiLoRAArmProducer, load_policy

        fake_week1_rules = [
            {
                "site": ["ribbon", "ribbon"],
                "when": {"a": ["ribbon"], "b": ["ribbon"]},
                "tree": {"do": "drop", "tags": ["ribbon"]},
            }
        ]

        with tempfile.TemporaryDirectory() as tmp:
            base_dir = os.path.join(tmp, "base_suite")
            csv_path = os.path.join(tmp, "danbooru.csv")
            _seed_cold_start_base_suite(tmp, base_dir, csv_path)

            # Inject a defect tag into corpus.json vocab to confirm objective is_defect stays active
            corpus_path = os.path.join(base_dir, "corpus.json")
            with open(corpus_path, encoding="utf-8") as fh:
                cdata = json.load(fh)
            self.assertIn("ribbon", cdata["vocab"])

            def _forbid_finalize(*_a, **_kw):
                raise AssertionError("Legacy week1 finalize() must NOT run in Base or Personalized mode")

            with mock.patch.dict(os.environ, {"COMFYVIEW_BUNDLED_DANBOORU_CSV": csv_path}, clear=False), \
                 mock.patch.object(finalize_mod, "program", return_value=fake_week1_rules), \
                 mock.patch.object(lora_produce, "finalize", side_effect=_forbid_finalize):
                pol = load_policy(base_dir)
                ex = pol["exploit"]
                prod = MultiLoRAArmProducer(
                    random.Random(7),
                    w_ts=ex["w_ts"],
                    w_keep=ex["w_keep"],
                    w_fail=ex["w_fail"],
                    w_ml_step=0.0,
                    use_ml_selector=True,
                    novel_bonus=ex["novel_bonus"],
                    device="cpu",
                    suite_dir=base_dir,
                    critic_path=None,
                    policy=pol,
                )
                try:
                    self.assertFalse(prod.use_legacy_auto_rules)
                    ribbon_ix = prod.ix["ribbon"]
                    self.assertFalse(
                        bool(prod.never_mask[ribbon_ix]),
                        "Base Mode must not mask tags dropped by legacy week1 auto_rules.json",
                    )
                    # Objective defect filter must still reject drawing defects
                    self.assertFalse(prod._can_inject_must("bad anatomy", "solo", False, set()))
                    out_tags = prod.one("solo", must=["ribbon"], n_cand=2, anti_near=False)
                    self.assertIn("ribbon", out_tags)
                finally:
                    prod.close()

                # Personalized standalone mode must also skip legacy week1 auto_rules.json
                with open(os.path.join(base_dir, "active_meta.json"), "w", encoding="utf-8") as fh:
                    json.dump({"mode": "personalized", "schema_version": 1, "at": "2026-12-11 12:00"}, fh)
                prod_pers = MultiLoRAArmProducer(
                    random.Random(7),
                    w_ts=0.0,
                    w_keep=0.0,
                    w_fail=0.0,
                    w_ml_step=0.0,
                    use_ml_selector=True,
                    novel_bonus=0.0,
                    device="cpu",
                    suite_dir=base_dir,
                    critic_path=None,
                    policy=pol,
                )
                try:
                    self.assertFalse(prod_pers.use_legacy_auto_rules)
                    self.assertFalse(bool(prod_pers.never_mask[prod_pers.ix["ribbon"]]))
                    out_tags_p = prod_pers.one("solo", must=["ribbon"], n_cand=2, anti_near=False)
                    self.assertIn("ribbon", out_tags_p)
                finally:
                    prod_pers.close()


if __name__ == "__main__":
    unittest.main(verbosity=2)
