import { api } from "../../api";
import type { Subset, WordGroup, Register } from "./types";

// Single home for the Tag Taxonomy preset storage conventions in unified `settings.json`
// (`classifier.subsets/wordGroups/registers` for `'default'`, `classifier.presets[name]` for
// named presets). Both Tag Taxonomy and Workshop Batch read presets through here.

export interface ClassifierPreset {
  subsets: Subset[];
  wordGroups: WordGroup[];
  registers: Register[];
}

/**
 * Load a Tag Taxonomy preset by name. Fields added after a preset was saved
 * (e.g. `registers`) fall back to empty. Throws if a named preset is missing.
 */
export async function loadClassifierPreset(presetName: string): Promise<ClassifierPreset> {
  const s = await api.getSettings();
  const cls = s?.classifier;
  if (presetName === 'default') {
    return {
      subsets: cls?.subsets?.length ? cls.subsets : [
        { id: 1, name: 'Tags', keywords: [], excludeKeywords: [] },
      ],
      wordGroups: cls?.wordGroups ?? [],
      registers: cls?.registers ?? [],
    };
  }
  const found = cls?.presets?.[presetName];
  if (!found) {
    throw new Error(`Preset '${presetName}' not found.`);
  }
  return {
    subsets: found.subsets ?? [],
    wordGroups: found.wordGroups ?? [],
    registers: found.registers ?? [],
  };
}

/** Names of the saved presets in `settings.json`. */
export async function listClassifierPresets(): Promise<string[]> {
  const s = await api.getSettings();
  return Object.keys(s?.classifier?.presets ?? {}).sort();
}
