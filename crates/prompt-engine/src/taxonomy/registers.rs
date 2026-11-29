//! Whole-line scene register classification via `NsfwMatcher` priority waterfall.

use comfy_core::settings::Register;
use rayon::prelude::*;
use serde::{Deserialize, Serialize};

use crate::nsfw::NsfwMatcher;

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TaxonomyRegister {
    pub id: u64,
    pub name: String,
    pub keywords: Vec<String>,
    #[serde(default, alias = "exclude_keywords")]
    pub exclude_keywords: Vec<String>,
    #[serde(default, alias = "is_fallback")]
    pub is_fallback: bool,
}

impl From<&Register> for TaxonomyRegister {
    fn from(r: &Register) -> Self {
        Self {
            id: r.id,
            name: r.name.clone(),
            keywords: r.keywords.clone(),
            exclude_keywords: r.exclude_keywords.clone(),
            is_fallback: r.is_fallback.unwrap_or(false),
        }
    }
}

impl From<Register> for TaxonomyRegister {
    fn from(r: Register) -> Self {
        Self::from(&r)
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RegisterClassificationResult {
    pub line_index: usize,
    pub register_id: u64,
}

pub type RegisterDef = TaxonomyRegister;

struct PreparedRegister {
    id: u64,
    include: NsfwMatcher,
    exclude: NsfwMatcher,
    is_fallback: bool,
}

/// Assign each line to exactly one register id via priority waterfall.
/// Returns `0` for every line if `registers` is empty.
pub fn classify_registers(lines: &[String], registers: &[TaxonomyRegister]) -> Vec<u64> {
    if registers.is_empty() {
        return vec![0; lines.len()];
    }

    let prepared: Vec<PreparedRegister> = registers
        .iter()
        .map(|r| PreparedRegister {
            id: r.id,
            include: NsfwMatcher::new(&r.keywords),
            exclude: NsfwMatcher::new(&r.exclude_keywords),
            is_fallback: r.is_fallback,
        })
        .collect();

    let fallback_id = prepared
        .iter()
        .find(|p| p.is_fallback)
        .unwrap_or_else(|| prepared.last().unwrap())
        .id;

    lines
        .par_iter()
        .map(|line| {
            let lower = line.to_lowercase();
            for p in &prepared {
                if p.is_fallback {
                    continue;
                }
                let included = p.include.matches_lowercase(&lower);
                let excluded = !p.exclude.is_empty() && p.exclude.matches_lowercase(&lower);
                if included && !excluded {
                    return p.id;
                }
            }
            fallback_id
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn reg(id: u64, name: &str, kw: &[&str], excl: &[&str], fallback: bool) -> TaxonomyRegister {
        TaxonomyRegister {
            id,
            name: name.to_string(),
            keywords: kw.iter().map(|s| s.to_string()).collect(),
            exclude_keywords: excl.iter().map(|s| s.to_string()).collect(),
            is_fallback: fallback,
        }
    }

    #[test]
    fn registers_waterfall_priority_and_fallback() {
        let registers = vec![
            reg(1, "explicit", &["sex", "cum"], &[], false),
            reg(2, "exposure", &["nude", "nipple"], &[], false),
            reg(3, "daily", &[], &[], true),
        ];
        let lines = vec![
            "after sex, cum in pussy, nipples".to_string(),
            "completely nude, nipples, blush".to_string(),
            "1girl, blue dress, outdoors".to_string(),
        ];
        assert_eq!(classify_registers(&lines, &registers), vec![1, 2, 3]);
    }

    #[test]
    fn registers_exclude_vetoes_match() {
        let registers = vec![
            reg(1, "exposure", &["nude"], &["completely nude"], false),
            reg(2, "daily", &[], &[], true),
        ];
        assert_eq!(
            classify_registers(&["completely nude, blush".to_string()], &registers),
            vec![2]
        );
    }

    #[test]
    fn registers_empty_returns_zeros() {
        assert_eq!(classify_registers(&["anything".to_string()], &[]), vec![0]);
    }

    #[test]
    fn registers_no_fallback_uses_last() {
        let registers = vec![
            reg(1, "explicit", &["sex"], &[], false),
            reg(2, "exposure", &["nude"], &[], false),
        ];
        assert_eq!(
            classify_registers(&["1girl, dress".to_string()], &registers),
            vec![2]
        );
    }
}
