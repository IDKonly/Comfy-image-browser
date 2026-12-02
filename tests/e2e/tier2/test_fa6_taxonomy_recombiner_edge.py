"""Tier 2 E2E tests for FA6: Tag Taxonomy & Recombiner boundary/negative cases."""

from __future__ import annotations

import sys
import unittest
from pathlib import Path

REPO_ROOT = Path(__file__).resolve().parents[3]
if str(REPO_ROOT) not in sys.path:
    sys.path.insert(0, str(REPO_ROOT))

from tests.e2e.lib.targets import TargetRegistry
from tests.e2e.lib.workspace import TempWorkspace, e2e_test
from tests.e2e.tier1.test_fa5_workshop_batch import (
    SAMPLE_TAG_DICT_CSV,
    run_gpui_unit_test,
    run_prompt_engine_probe,
)


@e2e_test(tier=2, area="FA6")
class TestFA6TaxonomyAndRecombinerEdge(unittest.TestCase):
    """Boundary, corner-case, and negative E2E tests for FA6."""

    def test_edge_01_deleting_active_subset_does_not_crash(self) -> None:
        """Deleting the currently active subset (dict_active_subset_id) falls back cleanly without panic."""
        reg = TargetRegistry()
        with TempWorkspace(prefix="fa6_t2_01_") as ws:
            run_gpui_unit_test(
                ws,
                reg,
                "prompt_studio::taxonomy::tests::deleting_active_subset_falls_back_cleanly_without_panic",
            )

    def test_edge_02_pure_var_toggle_never_emits_empty_keyword(self) -> None:
        """Toggling a pure {var} tag must never insert '' into keywords."""
        reg = TargetRegistry()
        with TempWorkspace(prefix="fa6_t2_02_") as ws:
            run_gpui_unit_test(
                ws,
                reg,
                "prompt_studio::taxonomy::tests::pure_var_tag_toggle_never_inserts_empty_keyword",
            )

    def test_edge_03_empty_source_and_regex_metacharacter_boundaries(self) -> None:
        """Verify empty/1-line bulk source, empty subsets/registers, and regex metacharacters."""
        reg = TargetRegistry()
        with TempWorkspace(prefix="fa6_t2_03_") as ws:
            # 1) Empty lines, empty subsets, empty registers -> safe empty/0 outputs
            empty_res = run_prompt_engine_probe(
                ws,
                reg,
                "taxonomy_classify",
                {
                    "config": {"subsets": [], "wordGroups": [], "registers": []},
                    "lines": ["", "   ", "1girl"],
                },
            )
            self.assertEqual(empty_res["register_ids"], [0, 0, 0])
            self.assertEqual(len(empty_res["classified"]), 3)

            # 2) Regex metacharacters in WordGroups and Subsets must match literally (no regex injection)
            meta_res = run_prompt_engine_probe(
                ws,
                reg,
                "taxonomy_classify",
                {
                    "config": {
                        "subsets": [
                            {"id": 1, "name": "Literal", "keywords": ["a.b", "c++", "(x)"], "excludeKeywords": []},
                        ],
                        "wordGroups": [
                            {"id": 1, "name": "series", "words": ["yuuka (blue archive)", "c++"]},
                        ],
                        "registers": [],
                    },
                    "lines": [
                        "a.b, axb, c++, (x), yuuka (blue archive)",
                    ],
                },
            )
            line_map = {s["id"]: s["matches"] for s in meta_res["classified"][0]["data"]}
            self.assertIn("a.b", line_map[1])
            self.assertIn("c++", line_map[1])
            self.assertIn("(x)", line_map[1])
            # "axb" must NOT match literal "a.b"
            self.assertIn("axb", line_map[0])

    def test_edge_04_recombiner_empty_corpus_whole_word_bare_forbidden_and_multi_outfit(self) -> None:
        """Verify 0-match/empty corpus, whole-word exclude_contains, BARE_FORBIDDEN, and multi-outfit guard."""
        reg = TargetRegistry()
        with TempWorkspace(prefix="fa6_t2_04_") as ws:
            # 1) Empty corpus -> no panic / zero division
            empty_rec = run_prompt_engine_probe(
                ws,
                reg,
                "recombine_run",
                {
                    "corpus_lines": [],
                    "options": {
                        "vary": ["clothing"],
                        "seed": 1,
                        "count": 5,
                        "keepQuality": False,
                        "outfitPieces": False,
                        "minorTagCap": 0,
                        "pinnedCharacter": [],
                        "excludeTags": [],
                        "excludeContains": [],
                        "excludeExceptions": [],
                        "disabledRules": [],
                    },
                },
            )
            self.assertEqual(empty_rec["prompts"], [])

            # 2) Whole-word exclude_contains ("fat" drops "fat roll" but keeps "(fate)"),
            #    exclude_exceptions keeps "textured blazer" despite "text",
            #    BARE_FORBIDDEN drops "blue background" / "blonde hair" / "red eyes" instead of emitting bare nouns,
            #    and pinned_character is shielded from exclude_contains.
            edge_rec = run_prompt_engine_probe(
                ws,
                reg,
                "recombine_run",
                {
                    "corpus_lines": [
                        "1girl, fat roll, (fate), english text, textured blazer, blue background, blonde hair, red eyes, white dress",
                        "1girl, bikini, white dress, red dress, starry sky",
                    ],
                    "options": {
                        "vary": ["clothing", "concept"],
                        "seed": 99,
                        "count": 4,
                        "keepQuality": False,
                        "outfitPieces": True,
                        "minorTagCap": 0,
                        "pinnedCharacter": ["fat cat mascot"],
                        "excludeTags": [],
                        "excludeContains": ["fat", "text"],
                        "excludeExceptions": ["textured blazer"],
                        "disabledRules": [],
                        "decolour": {
                            "enabled": True,
                            "stripPatterns": True,
                            "stripMaterials": False,
                        },
                    },
                    "tag_dict_csv": SAMPLE_TAG_DICT_CSV,
                },
            )
            for out in edge_rec["prompts"]:
                tags = [t.strip() for t in out.split(",") if t.strip()]
                self.assertIn("fat cat mascot", tags)
                self.assertNotIn("fat roll", tags)
                self.assertNotIn("english text", tags)
                # BARE_FORBIDDEN heads must never be emitted bare after decolour
                self.assertNotIn("background", tags)
                self.assertNotIn("hair", tags)
                self.assertNotIn("eyes", tags)
                # Multi-outfit guard: never emit two full outfits simultaneously
                outfit_hits = sum(1 for t in tags if t in ("bikini", "white dress", "red dress"))
                self.assertLessEqual(outfit_hits, 1, f"Multi-outfit leaked into output: {out!r}")

    def test_edge_05_export_dialect_skip_degrade_compact_and_benchmark_error(self) -> None:
        """Verify Dialect::Legacy Skip vs Degrade, Compact colours_patch, and empty benchmark path error."""
        reg = TargetRegistry()
        with TempWorkspace(prefix="fa6_t2_05_") as ws:
            # 1) Legacy + Skip reports skipped rules with non-empty reasons
            skip_res = run_prompt_engine_probe(
                ws,
                reg,
                "recombine_export_rules",
                {
                    "options": {
                        "dialect": "legacy",
                        "mode": "compact",
                        "colours": "all",
                        "onUnexportable": "skip",
                        "includeDisabled": False,
                        "disabledRules": [],
                        "enabledExtraRules": [],
                    },
                    "tag_dict_csv": SAMPLE_TAG_DICT_CSV,
                },
            )
            self.assertGreater(len(skip_res["skipped"]), 0, "Legacy dialect must report unexportable rules in skipped")
            for item in skip_res["skipped"]:
                self.assertTrue(item["id"])
                self.assertTrue(item["reason"].strip())
            # Compact mode provides colours_patch
            self.assertTrue(skip_res.get("coloursPatch"))

            # 2) Legacy + Degrade exports more (or equal) rules than Skip, and Explicit mode omits coloursPatch
            degrade_res = run_prompt_engine_probe(
                ws,
                reg,
                "recombine_export_rules",
                {
                    "options": {
                        "dialect": "legacy",
                        "mode": "explicit",
                        "colours": "all",
                        "onUnexportable": "degrade",
                        "includeDisabled": False,
                        "disabledRules": [],
                        "enabledExtraRules": [],
                    },
                    "tag_dict_csv": SAMPLE_TAG_DICT_CSV,
                },
            )
            self.assertGreaterEqual(degrade_res["rulesWritten"], skip_res["rulesWritten"])
            self.assertIsNone(degrade_res.get("coloursPatch"))

            # 3) Benchmark empty path / expression validation returns explicit error
            bench_err = run_prompt_engine_probe(
                ws,
                reg,
                "recombine_benchmark",
                {"wildcard_dir": "", "expression": ""},
            )
            self.assertFalse(bench_err["ok"])
            self.assertTrue(bench_err.get("error", "").strip())
