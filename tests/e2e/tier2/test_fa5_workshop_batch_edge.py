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
    run_prompt_engine_probe,
    run_vitest_probe,
)


@e2e_test(tier=2, area="FA5")
class TestFA5WorkshopAndBatchEdge(unittest.TestCase):
    """Boundary, corner-case, and negative E2E tests for FA5."""

    def test_edge_01_workshop_settings_empty_numeric_rejects_nan(self) -> None:
        """Clearing or invalidating Max words / Min tags / Max depth never emits NaN/null and reverts on blur."""
        reg = TargetRegistry()
        with TempWorkspace(prefix="fa5_t2_01_") as ws:
            repo_posix = reg.repo_root.resolve().as_posix()
            tsx = f"""
import {{ describe, it, expect, vi }} from 'vitest';
import {{ render, screen, fireEvent }} from '@testing-library/react';
import {{ WorkshopSettings }} from '{repo_posix}/src/components/wildcardtools/WorkshopSettings';

const makeFilter = () => ({{
  partial_match: [],
  exact_match: [],
  exceptions: [],
  max_words: 5,
  min_tags: 2,
  max_depth: 4,
  simple_mode: false,
  simple_exclusions: [],
  mix_mode: false,
  mix_depth: 0,
  mix_tandem_min_branches: 2,
  mix_tandem_ratio: 0.5,
  preserve_order: false,
  use_enhanced: false,
  drop_categories: [],
  identity_groups: [],
  abstract_facets: [],
  min_post_count: 0,
  result_order: 'source' as const,
  order_seed: 1,
}});

describe('FA5 WorkshopSettings numeric input bounds', () => {{
  it('emits zero NaN/null calls on empty/invalid inputs, reverts on blur, and commits valid integers', () => {{
    const onFilterChange = vi.fn();
    render(
      <WorkshopSettings
        threshold={{0.8}}
        onThresholdChange={{() => {{}}}}
        filter={{makeFilter()}}
        onFilterChange={{onFilterChange}}
      />
    );

    const maxWords = screen.getByLabelText('Max words per tag') as HTMLInputElement;
    const minTags = screen.getByLabelText('Min tags per group') as HTMLInputElement;
    const maxDepth = screen.getByLabelText('Max recursive depth') as HTMLInputElement;

    // 1) Clearing to '' emits zero calls and reverts to safe defaults on blur
    fireEvent.change(maxWords, {{ target: {{ value: '' }} }});
    fireEvent.change(minTags, {{ target: {{ value: '' }} }});
    fireEvent.change(maxDepth, {{ target: {{ value: '' }} }});
    expect(onFilterChange).not.toHaveBeenCalled();

    fireEvent.blur(maxWords);
    fireEvent.blur(minTags);
    fireEvent.blur(maxDepth);
    expect(maxWords.value).toBe('5');
    expect(minTags.value).toBe('2');
    expect(maxDepth.value).toBe('4');
    expect(onFilterChange).not.toHaveBeenCalled();

    // 2) Negative / non-numeric / decimal inputs emit zero calls and revert on blur
    for (const [el, expected] of [
      [maxWords, '5'],
      [minTags, '2'],
      [maxDepth, '4'],
    ] as const) {{
      for (const bad of ['-3', 'abc', '1.5']) {{
        fireEvent.change(el, {{ target: {{ value: bad }} }});
        expect(onFilterChange).not.toHaveBeenCalled();
        fireEvent.blur(el);
        expect(el.value).toBe(expected);
        expect(onFilterChange).not.toHaveBeenCalled();
      }}
    }}

    // 3) Valid non-negative integers emit 3 finite non-null integer calls
    fireEvent.change(maxWords, {{ target: {{ value: '0' }} }});
    fireEvent.change(minTags, {{ target: {{ value: '8' }} }});
    fireEvent.change(maxDepth, {{ target: {{ value: '3' }} }});

    expect(onFilterChange).toHaveBeenCalledTimes(3);
    expect(onFilterChange.mock.calls[0][0].max_words).toBe(0);
    expect(onFilterChange.mock.calls[1][0].min_tags).toBe(8);
    expect(onFilterChange.mock.calls[2][0].max_depth).toBe(3);

    for (const call of onFilterChange.mock.calls) {{
      const next = call[0];
      for (const field of ['max_words', 'min_tags', 'max_depth'] as const) {{
        expect(next[field]).not.toBeNull();
        expect(next[field]).not.toBeUndefined();
        expect(Number.isNaN(next[field])).toBe(false);
        expect(Number.isFinite(next[field])).toBe(true);
        expect(Number.isInteger(next[field])).toBe(true);
        expect(next[field]).toBeGreaterThanOrEqual(0);
      }}
    }}
  }});
}});
"""
            run_vitest_probe(ws, reg, "fa5_workshop_settings_nan.test.tsx", tsx)

    def test_edge_02_heart_emoticon_lora_isolation_and_case_boundary(self) -> None:
        """Verify <3 never breaks <lora:...> isolation, unbalanced braces clean up, and case rules hold."""
        reg = TargetRegistry()
        with TempWorkspace(prefix="fa5_t2_02_") as ws:
            repo_posix = reg.repo_root.resolve().as_posix()
            # 1) TS utils parity check
            tsx = f"""
import {{ describe, it, expect }} from 'vitest';
import {{ splitPromptTags, isPromptSyntaxToken }} from '{repo_posix}/src/components/wildcardtools/utils';

describe('FA5 <3 and <lora:...> token isolation', () => {{
  it('preserves <3 as content while isolating adjacent <lora:...> syntax tokens', () => {{
    const prompt = '1girl, <3, white sports bra<lora:style:0.8> <3 <lora:second:1.0>';
    const tags = splitPromptTags(prompt);
    expect(tags).toContain('<3');
    expect(tags).toContain('white sports bra');
    expect(tags).toContain('<lora:style:0.8>');
    expect(tags).toContain('<lora:second:1.0>');
    expect(isPromptSyntaxToken('<3')).toBe(false);
    expect(isPromptSyntaxToken('<lora:style:0.8>')).toBe(true);
    expect(isPromptSyntaxToken('<lora:second:1.0>')).toBe(true);
  }});
}});
"""
            run_vitest_probe(ws, reg, "fa5_heart_lora.test.tsx", tsx)

            # 2) Rust prompt-engine utils + case-sensitivity boundary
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
        """Verify pruneCoveredEntries prunes only rule-covered exact_match entries and preserves exceptions & all partial_match."""
        reg = TargetRegistry()
        with TempWorkspace(prefix="fa5_t2_03_") as ws:
            repo_posix = reg.repo_root.resolve().as_posix()
            tsx = f"""
import {{ describe, it, expect, vi, beforeEach, afterEach }} from 'vitest';
import {{ render, screen, fireEvent, waitFor }} from '@testing-library/react';
import {{ api }} from '{repo_posix}/src/api';
import {{ ToastProvider }} from '{repo_posix}/src/components/Toast';
import {{ WildcardTools }} from '{repo_posix}/src/components/WildcardTools';
import {{ useAppStore }} from '{repo_posix}/src/store/useAppStore';

describe('FA5 pruneCoveredEntries boundary behavior', () => {{
  beforeEach(() => {{
    vi.spyOn(api, 'tagDictStatus').mockResolvedValue({{
      installed: true,
      path: '/tmp/danbooru.csv',
      tagCount: 100,
      aliasCount: 10,
      updatedAt: 1700000000,
      sourceUrl: 'https://example.invalid',
    }});
    vi.spyOn(api, 'tagRuleCatalog').mockResolvedValue({{
      categories: [{{ id: 'character', label: 'Character', hint: 'chars' }}],
      identityGroups: [{{ id: 'hair', label: 'Hair', hint: 'hair' }}],
      facets: [],
    }});
    vi.spyOn(api, 'tagDictClassify').mockImplementation(async (tags: string[]) => {{
      const table: Record<string, any> = {{
        'aris (blue archive)': {{ tag: 'aris (blue archive)', category: 'character', count: 15000, identityGroup: null, facet: null }},
        'blonde hair': {{ tag: 'blonde hair', category: 'general', count: 500000, identityGroup: 'hair', facet: 'color:hair' }},
        'watermark': {{ tag: 'watermark', category: 'general', count: 200000, identityGroup: null, facet: null }},
        'hoshino (blue archive)': {{ tag: 'hoshino (blue archive)', category: 'character', count: 12000, identityGroup: null, facet: null }},
      }};
      return tags.map(t => table[t] ?? {{ tag: t, category: 'unknown', count: 0, identityGroup: null, facet: null }});
    }});
    vi.spyOn(api, 'readFilterFile').mockResolvedValue('');
    vi.spyOn(api, 'writeFilterFile').mockResolvedValue(undefined);
    vi.spyOn(api, 'getTagCounts').mockResolvedValue({{}});
    vi.spyOn(api, 'computeReach').mockResolvedValue(null as any);

    useAppStore.getState().setWorkshopFilter({{
      partial_match: ['blonde hair', 'watermark'],
      exact_match: ['aris (blue archive)', 'hoshino (blue archive)', 'custom_keep_exact'],
      exceptions: ['hoshino (blue archive)'],
      max_words: 0,
      min_tags: 1,
      max_depth: 4,
      simple_mode: false,
      simple_exclusions: [],
      mix_mode: false,
      mix_depth: 0,
      mix_tandem_min_branches: 2,
      mix_tandem_ratio: 0.5,
      preserve_order: false,
      use_enhanced: false,
      drop_categories: ['character'],
      identity_groups: ['hair'],
      abstract_facets: [],
      min_post_count: 0,
      result_order: 'source',
      order_seed: 1,
    }});

    vi.spyOn(api, 'getSettings').mockResolvedValue({{
      workshop: {{
        threshold: 0.5,
        recursive: false,
        filterSavedAt: 1,
        filter: useAppStore.getState().workshopFilter,
      }},
    }} as any);
    vi.spyOn(api, 'patchSettings').mockResolvedValue({{}} as any);
  }});

  afterEach(() => {{
    vi.restoreAllMocks();
  }});

  it('prunes covered exact_match entries while preserving exceptions, uncovered exact_match, and all partial_match entries', async () => {{
    render(
      <ToastProvider>
        <WildcardTools onClose={{() => {{}}}} images={{[]}} currentIndex={{0}} batchRange={{null}} />
      </ToastProvider>
    );

    const tagRulesBtn = await screen.findByRole('button', {{ name: /Tag rules/i }});
    fireEvent.click(tagRulesBtn);

    const pruneBtn = await screen.findByRole('button', {{ name: /Prune covered entries/i }});
    fireEvent.click(pruneBtn);

    await waitFor(() => {{
      const next = useAppStore.getState().workshopFilter;
      expect(next.exact_match).not.toContain('aris (blue archive)');
      expect(next.exact_match).toContain('hoshino (blue archive)');
      expect(next.exact_match).toContain('custom_keep_exact');
      expect(next.partial_match).toContain('blonde hair');
      expect(next.partial_match).toContain('watermark');
    }});
  }});
}});
"""
            run_vitest_probe(ws, reg, "fa5_prune_covered.test.tsx", tsx)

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
