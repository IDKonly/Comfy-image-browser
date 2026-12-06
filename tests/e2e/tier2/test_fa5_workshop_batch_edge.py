"""Tier 2 E2E tests for FA5: Wildcard Workshop & Batch Mode boundary/negative cases."""

from __future__ import annotations

import sys
import unittest
from pathlib import Path

REPO_ROOT = Path(__file__).resolve().parents[3]
if str(REPO_ROOT) not in sys.path:
    sys.path.insert(0, str(REPO_ROOT))

from tests.e2e.fixtures.generator import make_comfy_png
from tests.e2e.fixtures.sample_prompts import SFW_PROMPTS
from tests.e2e.lib.targets import TargetRegistry
from tests.e2e.lib.workspace import TempWorkspace, e2e_test
from tests.e2e.tier1.test_fa5_workshop_batch import (
    run_gpui_unit_test,
    run_prompt_engine_probe,
)


@e2e_test(tier=2, area="FA5")
class TestFA5WorkshopAndBatchEdge(unittest.TestCase):
    """Boundary, corner-case, and negative E2E tests for FA5."""

    def test_edge_01_workshop_settings_empty_numeric_rejects_nan(self) -> None:
        """Clearing or invalidating Max words / Min tags / Max depth never corrupts filter and reverts on blur."""
        reg = TargetRegistry()
        with TempWorkspace(prefix="fa5_t2_01_") as ws:
            run_gpui_unit_test(
                ws,
                reg,
                "prompt_studio::workshop::tests::workshop_numeric_inputs_reject_invalid_and_revert_on_blur",
            )

    def test_edge_02_heart_emoticon_lora_isolation_and_case_boundary(self) -> None:
        """Verify <3 never breaks <lora:...> isolation, unbalanced braces clean up, and case rules hold."""
        reg = TargetRegistry()
        with TempWorkspace(prefix="fa5_t2_02_") as ws:
            # Rust prompt-engine utils + case-sensitivity boundary
            tok_res = run_prompt_engine_probe(
                ws,
                reg,
                "utils_tokens",
                {
                    "prompt": "1girl, <3, white sports bra<lora:style:0.8> <3 <lora:second:1.0>",
                    "brace_input": "{{tag}, tag}}, a { b } }",
                },
            )
            tags = tok_res["tags"]
            flags = tok_res["syntax_flags"]
            self.assertIn("<3", tags)
            self.assertIn("<lora:style:0.8>", tags)
            self.assertIn("<lora:second:1.0>", tags)
            for t, is_syn in zip(tags, flags):
                if t == "<3":
                    self.assertFalse(is_syn, "<3 must not be treated as syntax token")
                elif t.startswith("<lora:"):
                    self.assertTrue(is_syn, f"{t} must be isolated as syntax token")

            balanced = tok_res["balanced"]
            self.assertEqual(balanced.count("{"), balanced.count("}"))

            # M1.2 / GPUI case-insensitive & normalize_tag boundary (exact_match, partial_match, exceptions)
            base_filter = {
                "partial_match": ["CENSOR"],
                "exact_match": ["solo", "blue_skirt"],
                "exceptions": ["Censored_Keep"],
                "max_words": 0,
                "min_tags": 1,
                "max_depth": 4,
                "simple_mode": False,
                "simple_exclusions": [],
                "mix_mode": False,
                "mix_depth": 0,
                "mix_tandem_min_branches": 2,
                "mix_tandem_ratio": 0.5,
                "preserve_order": True,
                "use_enhanced": False,
                "drop_categories": [],
                "identity_groups": [],
                "abstract_facets": [],
                "min_post_count": 0,
            }
            case_res = run_prompt_engine_probe(
                ws,
                reg,
                "workshop_filter",
                {
                    "prompts": [
                        "1girl, Solo, solo, Blue Skirt, mosaic censoring, censored keep"
                    ],
                    "filter": base_filter,
                },
            )
            self.assertEqual(len(case_res["lines"]), 1)
            case_tags = [t.strip() for t in case_res["lines"][0].split(",") if t.strip()]
            self.assertNotIn("Solo", case_tags)
            self.assertNotIn("solo", case_tags)
            self.assertNotIn("Blue Skirt", case_tags)
            self.assertNotIn("mosaic censoring", case_tags)
            self.assertIn("censored keep", case_tags)
            self.assertIn("1girl", case_tags)

            # simple_mode=True uses case-insensitive simple_exclusions and ignores exact_match
            simple_res = run_prompt_engine_probe(
                ws,
                reg,
                "workshop_filter",
                {
                    "prompts": ["1girl, Solo, solo"],
                    "filter": {
                        **base_filter,
                        "partial_match": [],
                        "exact_match": ["1girl"],
                        "exceptions": [],
                        "simple_mode": True,
                        "simple_exclusions": ["SOLO"],
                    },
                },
            )
            self.assertEqual(len(simple_res["lines"]), 1)
            simple_tags = [t.strip() for t in simple_res["lines"][0].split(",") if t.strip()]
            self.assertNotIn("Solo", simple_tags)
            self.assertNotIn("solo", simple_tags)
            self.assertIn("1girl", simple_tags)

    def test_edge_03_prune_covered_entries_partial_match_and_exceptions(self) -> None:
        """Verify prune_covered_entries prunes only rule-covered exact_match entries and preserves exceptions & partial_match."""
        reg = TargetRegistry()
        with TempWorkspace(prefix="fa5_t2_03_") as ws:
            run_gpui_unit_test(
                ws,
                reg,
                "prompt_studio::workshop::tests::prune_covered_entries_preserves_exceptions_and_partial_match",
            )

    def test_edge_04_empty_corpus_max_words_zero_empty_partial_and_conflicts(self) -> None:
        """Verify empty corpus, max_words=0, partial_match=[''], and conflicting include+exclude."""
        reg = TargetRegistry()
        with TempWorkspace(prefix="fa5_t2_04_") as ws:
            base_filter = {
                "partial_match": [""],
                "exact_match": ["solo"],
                "exceptions": ["solo"],
                "max_words": 0,
                "min_tags": 1,
                "max_depth": 4,
                "simple_mode": False,
                "simple_exclusions": [""],
                "mix_mode": False,
                "mix_depth": 0,
                "mix_tandem_min_branches": 2,
                "mix_tandem_ratio": 0.5,
                "preserve_order": True,
                "use_enhanced": False,
                "drop_categories": [],
                "identity_groups": [],
                "abstract_facets": [],
                "min_post_count": 0,
            }
            # Empty corpus returns [] cleanly
            empty_res = run_prompt_engine_probe(
                ws, reg, "workshop_filter", {"prompts": [], "filter": base_filter}
            )
            self.assertEqual(empty_res["lines"], [])

            # max_words=0 and partial_match=[""] must NOT drop tags; exceptions rescues solo
            keep_res = run_prompt_engine_probe(
                ws,
                reg,
                "workshop_filter",
                {"prompts": ["1girl, solo, very long descriptive phrase"], "filter": base_filter},
            )
            self.assertEqual(len(keep_res["lines"]), 1)
            tags = [t.strip() for t in keep_res["lines"][0].split(",") if t.strip()]
            self.assertIn("solo", tags)
            self.assertIn("very long descriptive phrase", tags)

            # All-excluded prompt produces no malformed `{,}` lines
            all_dropped = run_prompt_engine_probe(
                ws,
                reg,
                "workshop_filter",
                {
                    "prompts": ["drop_me"],
                    "filter": dict(base_filter, exact_match=["drop_me"], exceptions=[]),
                },
            )
            for ln in all_dropped["lines"]:
                self.assertNotIn("{,", ln)

    def test_edge_05_batch_empty_folder_unicode_sanitization_and_path_traversal(self) -> None:
        """Verify batch empty/nsfwOnly-on-SFW errors, Unicode/illegal char sanitization, and traversal guard."""
        reg = TargetRegistry()
        with TempWorkspace(prefix="fa5_t2_05_") as ws:
            # 1) Empty source folder -> explicit error, zero files written
            empty_src = ws.library_dir / "empty_src"
            empty_src.mkdir(parents=True, exist_ok=True)
            empty_out = ws.output_dir / "empty_out"
            empty_out.mkdir(parents=True, exist_ok=True)
            res_empty = run_prompt_engine_probe(
                ws,
                reg,
                "workshop_batch",
                {
                    "config": {
                        "sourceFolder": str(empty_src),
                        "outputFolder": str(empty_out),
                        "recursive": False,
                        "separationMode": "all",
                        "nsfwTags": ["nsfw"],
                        "saveRaw": False,
                        "removeDuplicates": True,
                        "datePrefix": False,
                        "preset": {
                            "subsets": [{"id": 1, "name": "All", "keywords": ["1girl"], "excludeKeywords": []}],
                            "wordGroups": [],
                            "registers": [],
                        },
                    }
                },
            )
            self.assertIn("error", res_empty)
            self.assertEqual(list(empty_out.iterdir()), [])

            # 2) nsfwOnly on all-SFW corpus -> explicit error / zero empty .txt written
            sfw_only_src = ws.library_dir / "sfw_only"
            sfw_only_src.mkdir(parents=True, exist_ok=True)
            (sfw_only_src / "sfw.png").write_bytes(make_comfy_png(positive=SFW_PROMPTS[0]))
            nsfw_out = ws.output_dir / "nsfw_out"
            nsfw_out.mkdir(parents=True, exist_ok=True)
            res_nsfw = run_prompt_engine_probe(
                ws,
                reg,
                "workshop_batch",
                {
                    "config": {
                        "sourceFolder": str(sfw_only_src),
                        "outputFolder": str(nsfw_out),
                        "recursive": False,
                        "separationMode": "nsfwOnly",
                        "nsfwTags": ["nsfw", "nude", "explicit"],
                        "saveRaw": False,
                        "removeDuplicates": True,
                        "datePrefix": False,
                        "preset": {
                            "subsets": [{"id": 1, "name": "Subject", "keywords": ["1girl"], "excludeKeywords": []}],
                            "wordGroups": [],
                            "registers": [],
                        },
                    }
                },
            )
            self.assertIn("error", res_nsfw)
            self.assertEqual(list(nsfw_out.iterdir()), [])

            # 3) Korean/Unicode + illegal Windows characters sanitized in batch filenames
            unicode_out = ws.unicode_dir("별빛_출력", base="output")
            res_uni = run_prompt_engine_probe(
                ws,
                reg,
                "workshop_batch",
                {
                    "config": {
                        "sourceFolder": str(sfw_only_src),
                        "outputFolder": str(unicode_out),
                        "recursive": False,
                        "separationMode": "all",
                        "nsfwTags": [],
                        "saveRaw": True,
                        "removeDuplicates": False,
                        "datePrefix": False,
                        "preset": {
                            "subsets": [
                                {"id": 1, "name": '별빛:캐릭터/a*b?"c<d>e|f', "keywords": ["1girl"], "excludeKeywords": []}
                            ],
                            "wordGroups": [],
                            "registers": [],
                        },
                    }
                },
            )
            self.assertNotIn("error", res_uni)
            for saved in res_uni.get("savedFiles", []):
                p = Path(saved)
                self.assertTrue(p.is_file(), f"Expected sanitized Unicode output file at {p}")
                for bad in ('*', '?', '"', '<', '>', '|', ':'):
                    self.assertNotIn(bad, p.name)

            # 4) Path traversal and illegal extension rejection
            for bad_filter in ("../escape.txt", "C:/evil.txt", "script.bat", ""):
                g = run_prompt_engine_probe(
                    ws,
                    reg,
                    "path_guard",
                    {"filter_name": bad_filter, "export_path": str(ws.output_dir / "bad.exe")},
                )
                self.assertFalse(g["filter_ok"], f"Filter filename {bad_filter!r} must be rejected")
                self.assertFalse(g["export_ok"], ".exe export target must be rejected")
