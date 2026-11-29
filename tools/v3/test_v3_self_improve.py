"""Isolated unit & integration tests for v3 prompt AI upgrades (Phases 1-2).
Never mutates live %APPDATA% models, SQLite DBs, or KB checkpoints.
"""
import json
import math
import os
import random
import shutil
import sys
import tempfile
import threading
import unittest
from http.server import BaseHTTPRequestHandler, HTTPServer
from unittest import mock

import numpy as np
import torch

HERE = os.path.dirname(os.path.abspath(__file__))
TOOLS = os.path.dirname(HERE)
sys.path[:0] = [TOOLS, os.path.normpath(os.path.join(TOOLS, "..", "experiments", "multicast")), os.path.normpath(os.path.join(TOOLS, "..", "experiments", "autoloop"))]

from v3 import comfy_send, failure_ml, lora_retrain, qwen_reranker  # noqa: E402
from v3.lm import GIVEN, SPECIAL  # noqa: E402
from v3.lora_lm import CTX, MultiLoRAGPT, SUITE_DIR, train_lora_dpo  # noqa: E402
from v3.lora_produce import MultiLoRAArmProducer, default_policy, production  # noqa: E402
from v3.qwen_reranker import QwenRerankerNet  # noqa: E402
from v3.r10_round import Near  # noqa: E402
from v3.store import clean_raw_prompt, connect, record_generated_prompts, sha1, tags_of, vocab_hash_of  # noqa: E402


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

    def test_explore_exploit_arm_switching_and_batch_diversity(self):
        with tempfile.TemporaryDirectory() as tmp:
            state_path = os.path.join(tmp, "state.json")
            prod = production(random.Random(321), device="cpu", state_path=state_path)
            arms = set()
            for idx in range(6):
                prod.rng = random.Random(500 + idx)
                prod.one("solo", n_cand=2, explore=0.5, anti_near=True)
                arms.add(prod.last_meta["arm"])
            prod.save()
            self.assertTrue(os.path.exists(state_path))
            self.assertGreaterEqual(len(arms), 2, f"expected explore+exploit arms, saw {arms}")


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
            open(os.path.join(suite_dir, "best.pt"), "w").write("new_model")
            open(os.path.join(suite_dir, "corpus.json"), "w").write("{}")
            open(critic_path, "w").write("new_critic")
            open(reranker_path, "w").write("new_reranker")
            open(os.path.join(snap_dir, "best.pt"), "w").write("old_model")
            open(os.path.join(snap_dir, "corpus.json"), "w").write('{"v":1}')
            open(os.path.join(snap_dir, "failure_ml.pt"), "w").write("old_critic")
            open(os.path.join(snap_dir, "qwen_reranker.pt"), "w").write("old_reranker")

            with self.assertRaises(ValueError):
                lora_retrain.rollback_snapshot("../escape", suite_dir=suite_dir, critic_path=critic_path,
                                               reranker_path=reranker_path)

            con = connect(os.path.join(tmp, "db.sqlite"))
            res = lora_retrain.rollback_snapshot("prev_20261129_180000", suite_dir=suite_dir, critic_path=critic_path,
                                                 reranker_path=reranker_path, con=con)
            con.close()
            self.assertEqual(res["status"], "rolled_back")
            self.assertEqual(open(os.path.join(suite_dir, "best.pt")).read(), "old_model")
            self.assertEqual(open(critic_path).read(), "old_critic")
            self.assertEqual(open(reranker_path).read(), "old_reranker")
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
        import sqlite3
        from v3.store import DB

        z = np.load(qwen_reranker.EMB_CACHE_PATH, allow_pickle=True)
        cache = {str(pid): vec.astype(np.float32) for pid, vec in zip(z["pids"], z["emb"])}
        con = sqlite3.connect(f"file:{DB}?mode=ro", uri=True)
        samples = []
        for (raw_txt,) in con.execute("SELECT text FROM prompt LIMIT 200"):
            T = [t.replace("_", " ").strip() for t in tags_of(raw_txt) if t.strip()]
            txt = ", ".join(T)
            pid = sha1(txt)
            if pid in cache:
                samples.append((txt, cache[pid]))
                if len(samples) >= 4:
                    break
        con.close()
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


if __name__ == "__main__":
    unittest.main(verbosity=2)
