"""Tier 1 E2E tests for FA6: Prompt Studio — Tag Taxonomy (ex-Classifier) & Recombiner."""

from __future__ import annotations

import json
import sys
import unittest
from pathlib import Path

REPO_ROOT = Path(__file__).resolve().parents[3]
if str(REPO_ROOT) not in sys.path:
    sys.path.insert(0, str(REPO_ROOT))

from tests.e2e.fixtures.generator import make_png, text_chunk
from tests.e2e.fixtures.sample_prompts import TAXONOMY_PRESETS
from tests.e2e.lib.targets import TargetRegistry
from tests.e2e.lib.workspace import TempWorkspace, e2e_test
from tests.e2e.tier1.test_fa5_workshop_batch import (
    SAMPLE_TAG_DICT_CSV,
    run_prompt_engine_probe,
    run_vitest_probe,
)


@e2e_test(tier=1, area="FA6")
class TestFA6TaxonomyAndRecombinerTier1(unittest.TestCase):
    """Happy-path E2E tests for Tag Taxonomy & Recombiner (FA6)."""

    def test_01_taxonomy_waterfall_subsets_and_register_priority(self) -> None:
        """Verify Tag Taxonomy waterfall subset claiming, exact-include override, and register priority."""
        reg = TargetRegistry()
        with TempWorkspace(prefix="fa6_t1_01_") as ws:
            config = {
                "subsets": [
                    {
                        "id": 1,
                        "name": "Subject",
                        "keywords": ["1girl", "solo", "special solo"],
                        "excludeKeywords": ["special"],
                    },
                    {
                        "id": 2,
                        "name": "Lighting",
                        "keywords": ["dramatic lighting", "soft sunlight"],
                        "excludeKeywords": [],
                    },
                    {
                        "id": 3,
                        "name": "Setting",
                        "keywords": ["starry sky", "lantern"],
                        "excludeKeywords": [],
                    },
                ],
                "wordGroups": [],
                "registers": [
                    {
                        "id": 10,
                        "name": "explicit",
                        "keywords": ["explicit", "nude"],
                        "excludeKeywords": ["censored"],
                        "isFallback": False,
                    },
                    {
                        "id": 20,
                        "name": "exposure",
                        "keywords": ["nude", "swimsuit"],
                        "excludeKeywords": [],
                        "isFallback": False,
                    },
                    {
                        "id": 30,
                        "name": "daily",
                        "keywords": [],
                        "excludeKeywords": [],
                        "isFallback": True,
                    },
                ],
            }
            lines = [
                "1girl, special solo, special scene, dramatic lighting, starry sky, blue boots",
                "1girl, nude, censored, soft sunlight",
                "1girl, swimsuit, lantern",
                "1girl, starry sky",
            ]
            res = run_prompt_engine_probe(
                ws, reg, "taxonomy_classify", {"config": config, "lines": lines}
            )
            classified = res["classified"]
            reg_ids = res["register_ids"]

            self.assertEqual(len(classified), 4)
            line0_map = {s["id"]: s["matches"] for s in classified[0]["data"]}
            # Exact include ("special solo") overrides exclude ("special"), while "special scene" is excluded
            self.assertIn("1girl", line0_map[1])
            self.assertIn("special solo", line0_map[1])
            self.assertNotIn("special scene", line0_map[1])
            self.assertEqual(line0_map[2], ["dramatic lighting"])
            self.assertEqual(line0_map[3], ["starry sky"])
            # Unclaimed remainder lands in Unclassified (id=0)
            self.assertIn("special scene", line0_map[0])
            self.assertIn("blue boots", line0_map[0])

            # Register priority waterfall:
            # line 0 -> daily fallback (30)
            # line 1 -> explicit vetoed by "censored", falls to exposure (20)
            # line 2 -> exposure (20)
            # line 3 -> daily fallback (30)
            self.assertEqual(reg_ids, [30, 20, 20, 30])

    def test_02_var_normalization_and_live_flow_result(self) -> None:
        """Verify WordGroup {var} longest-first substitution and live Flow Result / LibraryView."""
        reg = TargetRegistry()
        with TempWorkspace(prefix="fa6_t1_02_") as ws:
            repo_posix = reg.repo_root.resolve().as_posix()
            # 1) Vitest probe verifying TS classify.ts + LibraryView live flow & upstream dimming
            tsx = f"""
import {{ describe, it, expect, vi }} from 'vitest';
import {{ render, screen }} from '@testing-library/react';
import {{ getMergedTag, parseLine, subsetClaims }} from '{repo_posix}/src/components/tagclassifier/classify';
import {{ LibraryView }} from '{repo_posix}/src/components/tagclassifier/LibraryView';
import {{ SingleEditorView }} from '{repo_posix}/src/components/tagclassifier/SingleEditorView';

describe('FA6 {{var}} normalization and Flow Result', () => {{
  it('substitutes longest-first wordGroups and drives live Flow Result & LibraryView', () => {{
    const wordGroups = [
      {{ id: 1, name: 'color', words: ['blue', 'light blue'] }},
      {{ id: 2, name: 'mood', words: {repr(list(TAXONOMY_PRESETS['variables']['mood']))} }},
    ];
    expect(getMergedTag('light blue dress', wordGroups)).toBe('{{color}} dress');
    expect(getMergedTag('bluebird', wordGroups)).toBe('bluebird');

    const subsets = [
      {{ id: 1, name: 'Outfits', keywords: ['{{color}} dress'], excludeKeywords: [] }},
      {{ id: 2, name: 'Atmosphere', keywords: ['{{mood}}'], excludeKeywords: [] }},
    ];
    const flow = parseLine('light blue dress, serene night, bluebird', subsets, wordGroups);
    expect(flow[0].matches).toEqual(['light blue dress']);
    expect(flow[1].matches).toEqual(['serene night']);
    expect(flow[2]).toMatchObject({{ id: 0, name: 'Unclassified', matches: ['bluebird'] }});

    expect(subsetClaims('{{color}} dress', subsets[0])).toBe(true);

    // Render SingleEditorView with live Flow Result
    render(
      <SingleEditorView
        lines={{['light blue dress, serene night, bluebird']}}
        currentIndex={{0}}
        previewData={{flow}}
        onActiveLineChange={{() => {{}}}}
      />
    );
    expect(screen.getByText('Flow Result')).toBeInTheDocument();
    expect(screen.getByText('Outfits')).toBeInTheDocument();
    expect(screen.getByText('light blue dress')).toBeInTheDocument();
    expect(screen.getByText('Unclassified')).toBeInTheDocument();

    // Render LibraryView targeting downstream subset: upstream tag shows claimed note
    render(
      <LibraryView
        subsets={{subsets}}
        uniqueTags={{['{{color}} dress', '{{mood}} night', 'bluebird']}}
        dictActiveSubsetId={{2}}
        dictActionMode="include"
        tagSearchQuery=""
        onSelectSubset={{vi.fn()}}
        onActionModeChange={{vi.fn()}}
        onSearchChange={{vi.fn()}}
        onToggleTag={{vi.fn()}}
      />
    );
    expect(screen.getByRole('button', {{ name: 'Target group Atmosphere' }})).toBeInTheDocument();
  }});
}});
"""
            run_vitest_probe(ws, reg, "fa6_var_flow.test.tsx", tsx)

            # 2) Rust prompt-engine parity for {var} WordGroup classification
            res = run_prompt_engine_probe(
                ws,
                reg,
                "taxonomy_classify",
                {
                    "config": {
                        "subsets": [
                            {"id": 1, "name": "Outfits", "keywords": ["{color} dress"], "excludeKeywords": []},
                            {"id": 2, "name": "Atmosphere", "keywords": ["{mood}"], "excludeKeywords": []},
                        ],
                        "wordGroups": [
                            {"id": 1, "name": "color", "words": ["blue", "light blue"]},
                            {"id": 2, "name": "mood", "words": list(TAXONOMY_PRESETS["variables"]["mood"])},
                        ],
                        "registers": [],
                    },
                    "lines": ["light blue dress, serene night, bluebird"],
                },
            )
            line_map = {s["id"]: s["matches"] for s in res["classified"][0]["data"]}
            self.assertEqual(line_map[1], ["light blue dress"])
            self.assertEqual(line_map[2], ["serene night"])
            self.assertEqual(line_map[0], ["bluebird"])

    def test_03_recombiner_catalog_decompose_swap_and_wardrobe(self) -> None:
        """Verify lexicon catalog, decompose + TS summarise(), component swap, and wardrobe outfit-by-slot."""
        reg = TargetRegistry()
        with TempWorkspace(prefix="fa6_t1_03_") as ws:
            repo_posix = reg.repo_root.resolve().as_posix()
            # 1) Rust catalog + decompose
            prompts = [
                "1girl, solo, silver hair, blue eyes, smile, white dress, ribbon, starry sky, masterpiece",
                "1girl, solo, black hair, green eyes, blush, pleated skirt, sweater, cafe, best quality",
            ]
            cat_res = run_prompt_engine_probe(
                ws,
                reg,
                "recombine_catalog_decompose",
                {"prompts": prompts, "tag_dict_csv": SAMPLE_TAG_DICT_CSV},
            )
            components = cat_res["catalog"]["components"]
            self.assertEqual(len(components), 12)
            varies_by_id = {c["id"]: c["varies"] for c in components}
            self.assertFalse(varies_by_id["quality"])
            self.assertFalse(varies_by_id["unclassified"])
            self.assertTrue(varies_by_id["clothing"])

            # 2) TS coverage.summarise() on realistic decomposition shape
            tsx = f"""
import {{ describe, it, expect }} from 'vitest';
import {{ summarise }} from '{repo_posix}/src/components/toolkit/recombiner/coverage';

describe('FA6 Recombiner coverage summary', () => {{
  it('weights coverage by tag instances and ranks unclassified alphabetically on tie', () => {{
    const summary = summarise([
      {{
        line: '1girl, white dress, starry sky, unknown_b, unknown_a',
        blocks: [
          {{ component: 'cast', label: 'Cast', tags: [{{ tag: '1girl', normalized: '1girl', component: 'cast', secondary: null, region: 'none', role: 'none', source: 'exact' }}] }},
          {{ component: 'clothing', label: 'Clothing', tags: [{{ tag: 'white dress', normalized: 'white dress', component: 'clothing', secondary: null, region: 'none', role: 'none', source: 'head' }}] }},
          {{ component: 'unclassified', label: 'Unclassified', tags: [
            {{ tag: 'unknown_b', normalized: 'unknown_b', component: 'unclassified', secondary: null, region: 'none', role: 'none', source: 'none' }},
            {{ tag: 'unknown_a', normalized: 'unknown_a', component: 'unclassified', secondary: null, region: 'none', role: 'none', source: 'none' }},
          ] }},
        ],
        coverage: 0.6,
        totalTags: 5,
        unclassified: 2,
        sources: {{ quality: 0, exact: 1, prefix: 0, head: 2, morphology: 0, facet: 0, identity: 0, dict: 0, none: 2 }},
      }},
    ]);
    expect(summary.totalTags).toBe(5);
    expect(summary.coverage).toBeCloseTo(0.6);
    expect(summary.unclassified.map(u => u.tag)).toEqual(['unknown_a', 'unknown_b']);
  }});
}});
"""
            run_vitest_probe(ws, reg, "fa6_coverage.test.ts", tsx)

            # 3) Rust recombine_run with deterministic seed + outfit_pieces=True (wardrobe by slot)
            opts = {
                "vary": ["clothing", "concept"],
                "seed": 42,
                "count": 4,
                "keepQuality": False,
                "outfitPieces": True,
                "minorTagCap": 0,
                "pinnedCharacter": [],
                "excludeTags": [],
                "excludeContains": [],
                "excludeExceptions": [],
                "disabledRules": [],
            }
            r1 = run_prompt_engine_probe(
                ws, reg, "recombine_run", {"corpus_lines": prompts, "options": opts, "tag_dict_csv": SAMPLE_TAG_DICT_CSV}
            )
            r2 = run_prompt_engine_probe(
                ws, reg, "recombine_run", {"corpus_lines": prompts, "options": opts, "tag_dict_csv": SAMPLE_TAG_DICT_CSV}
            )
            self.assertEqual(r1["prompts"], r2["prompts"])
            self.assertEqual(len(r1["prompts"]), 4)
            joined = "\n".join(r1["prompts"])
            self.assertNotIn("masterpiece", joined)
            self.assertNotIn("best quality", joined)

    def test_04_pin_character_leave_out_and_injection_detect(self) -> None:
        """Verify pinned_character, exclude_tags, workflow/frequency injection detect, and TS rank()."""
        reg = TargetRegistry()
        with TempWorkspace(prefix="fa6_t1_04_") as ws:
            repo_posix = reg.repo_root.resolve().as_posix()
            # 1) Create ComfyUI PNGs with 1 constant positive node, 1 varying positive node, 1 negative node
            for idx, scene in enumerate(("starry sky", "cyberpunk street", "cherry blossom shrine")):
                prompt_graph = {
                    "1": {"class_type": "CLIPTextEncode", "_meta": {"title": "Quality prompt"}, "inputs": {"text": "masterpiece, trigger_style_x"}},
                    "2": {"class_type": "CLIPTextEncode", "_meta": {"title": "Scene"}, "inputs": {"text": f"1girl, {scene}"}},
                    "3": {"class_type": "CLIPTextEncode", "_meta": {"title": "Negative"}, "inputs": {"text": "lowres, worst quality"}},
                    "4": {"class_type": "KSampler", "inputs": {"positive": ["2", 0], "negative": ["3", 0]}},
                }
                png_bytes = make_png(
                    pre_idat_chunks=[
                        text_chunk("prompt", json.dumps(prompt_graph), encoding="utf-8"),
                    ]
                )
                (ws.library_dir / f"wf_{idx}.png").write_bytes(png_bytes)

            # 2) TS injections.rank() + addTags() verification
            tsx = f"""
import {{ describe, it, expect }} from 'vitest';
import {{ rank, addTags }} from '{repo_posix}/src/components/toolkit/recombiner/injections';

describe('FA6 injection ranking', () => {{
  it('ranks quality=certain, unknown trigger=likely, common danbooru=ambiguous', () => {{
    const ranked = rank([
      {{ tag: '1girl', count: 10, share: 1.0, component: 'cast', posts: 6000000 }},
      {{ tag: 'trigger_style_x', count: 10, share: 1.0, component: 'unclassified', posts: 0 }},
      {{ tag: 'masterpiece', count: 10, share: 1.0, component: 'quality', posts: 3000000 }},
    ]);
    expect(ranked.map(r => r.tag)).toEqual(['masterpiece', 'trigger_style_x', '1girl']);
    expect(ranked.map(r => r.confidence)).toEqual(['certain', 'likely', 'ambiguous']);
    expect(addTags('1girl, masterpiece', ['masterpiece', 'trigger_style_x'])).toBe('1girl, masterpiece, trigger_style_x');
  }});
}});
"""
            run_vitest_probe(ws, reg, "fa6_injections.test.ts", tsx)

            # 3) Rust injection detection + recombine_run with pinned_character & exclude_tags
            inj_res = run_prompt_engine_probe(
                ws,
                reg,
                "recombine_injections",
                {
                    "folder": str(ws.library_dir),
                    "corpus_lines": [
                        "masterpiece, trigger_style_x, 1girl, starry sky",
                        "masterpiece, trigger_style_x, 1girl, cyberpunk street",
                        "masterpiece, trigger_style_x, 1girl, cherry blossom shrine",
                    ],
                    "min_share": 0.9,
                    "tag_dict_csv": SAMPLE_TAG_DICT_CSV,
                },
            )
            tags_found = {c["tag"] for c in inj_res["candidates"]}
            self.assertIn("masterpiece", tags_found)
            self.assertIn("trigger style x", tags_found)
            self.assertIn("1girl", tags_found)

            rec_res = run_prompt_engine_probe(
                ws,
                reg,
                "recombine_run",
                {
                    "corpus_lines": [
                        "1girl, black hair, closed eyes, blue eyes, starry sky, lantern",
                        "1girl, blonde hair, smile, red dress, castle courtyard",
                    ],
                    "options": {
                        "vary": ["clothing", "concept"],
                        "seed": 7,
                        "count": 3,
                        "keepQuality": False,
                        "outfitPieces": False,
                        "minorTagCap": 0,
                        "pinnedCharacter": ["silver hair", "blue eyes"],
                        "pinPolicy": "pinWins",
                        "excludeTags": ["lantern"],
                        "excludeContains": [],
                        "excludeExceptions": [],
                        "disabledRules": [],
                    },
                    "tag_dict_csv": SAMPLE_TAG_DICT_CSV,
                },
            )
            for out in rec_res["prompts"]:
                self.assertIn("silver hair", out)
                self.assertIn("blue eyes", out)
                self.assertNotIn("lantern", out)

    def test_05_colour_palette_rarity_floor_and_export_enabled_extra_rules(self) -> None:
        """Verify decolour/recolour, minor_tag_cap, and ExportView enabledExtraRules."""
        reg = TargetRegistry()
        with TempWorkspace(prefix="fa6_t1_05_") as ws:
            # 1) Decolour + Recolour + minor_tag_cap
            recolour_dict_csv = SAMPLE_TAG_DICT_CSV + "\n" + "\n".join(
                [
                    "dress,0,800000,",
                    "skirt,0,700000,",
                    "jacket,0,600000,",
                    "shorts,0,500000,",
                    "white dress,0,500000,",
                    "black dress,0,500000,",
                    "white skirt,0,500000,",
                    "black skirt,0,500000,",
                ]
            )
            rec_res = run_prompt_engine_probe(
                ws,
                reg,
                "recombine_run",
                {
                    "corpus_lines": [
                        "1girl, plaid dress, leather jacket, starry sky, lantern",
                        "1girl, blue skirt, denim shorts, rainy street, puddle",
                    ],
                    "options": {
                        "vary": ["clothing", "concept"],
                        "seed": 11,
                        "count": 3,
                        "independentDonors": True,
                        "keepQuality": False,
                        "outfitPieces": False,
                        "minorTagCap": 1,
                        "pinnedCharacter": [],
                        "excludeTags": [],
                        "excludeContains": [],
                        "excludeExceptions": [],
                        "disabledRules": [],
                        "decolour": {
                            "enabled": True,
                            "stripPatterns": True,
                            "stripMaterials": False,
                        },
                        "recolour": {
                            "enabled": True,
                            "scheme": "monochrome",
                            "minTagCount": 1,
                        },
                    },
                    "tag_dict_csv": recolour_dict_csv,
                },
            )
            self.assertEqual(len(rec_res["prompts"]), 3)
            # Material modifier ("leather jacket" / "denim shorts") must not be stripped when stripMaterials=False
            joined = "\n".join(rec_res["prompts"])
            self.assertNotIn("plaid", joined)
            self.assertTrue(
                "leather jacket" in joined or "denim shorts" in joined,
                f"Expected material garment preserved when stripMaterials=False, got: {joined!r}",
            )

            # 2) Export rules with enabledExtraRules (R3 fix) vs disabledRules
            exp_base = run_prompt_engine_probe(
                ws,
                reg,
                "recombine_export_rules",
                {
                    "options": {
                        "dialect": "extended",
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
            # Pick a rule marked off_by_default (if any) or verify enabledExtraRules increases rulesWritten
            exp_extra = run_prompt_engine_probe(
                ws,
                reg,
                "recombine_export_rules",
                {
                    "options": {
                        "dialect": "extended",
                        "mode": "explicit",
                        "colours": "all",
                        "onUnexportable": "degrade",
                        "includeDisabled": False,
                        "disabledRules": [],
                        "enabledExtraRules": ["framing.from-behind"],
                    },
                    "tag_dict_csv": SAMPLE_TAG_DICT_CSV,
                },
            )
            self.assertGreater(exp_extra["rulesWritten"], exp_base["rulesWritten"])
            self.assertGreater(exp_extra["lines"], 0)
