//! Bounded `{a|b}` dynamic-prompt Cartesian expansion.

use super::utils::find_innermost_braces;

pub const DEFAULT_MAX_EXPANSIONS: usize = 10_000;

/// Expand nested `{a|b}` wildcard choices into flat prompt lines, failing cleanly if the
/// Cartesian product would exceed `max_variations`.
pub fn expand_single_line_bounded(
    text: &str,
    max_variations: usize,
) -> Result<Vec<String>, String> {
    if max_variations == 0 {
        return Err("Wildcard expansion limit must be greater than 0".to_string());
    }
    let mut variations = vec![text.to_string()];
    loop {
        let mut new_variations = Vec::new();
        let mut has_expansion = false;
        for var in variations {
            if let Some((start, end)) = find_innermost_braces(&var) {
                has_expansion = true;
                let prefix = &var[..start];
                let suffix = &var[end + 1..];
                let content = &var[start + 1..end];
                let options: Vec<&str> = content.split('|').collect();
                if new_variations.len().saturating_add(options.len()) > max_variations {
                    return Err(format!(
                        "Wildcard expansion exceeded cap of {max_variations} variations"
                    ));
                }
                for opt in options {
                    new_variations.push(format!("{prefix}{opt}{suffix}"));
                }
            } else {
                if new_variations.len().saturating_add(1) > max_variations {
                    return Err(format!(
                        "Wildcard expansion exceeded cap of {max_variations} variations"
                    ));
                }
                new_variations.push(var);
            }
        }
        variations = new_variations;
        if !has_expansion {
            break;
        }
    }

    Ok(variations
        .into_iter()
        .map(|v| {
            let parts: Vec<_> = v
                .split(',')
                .map(|s| s.trim().to_string())
                .filter(|s| !s.is_empty())
                .collect();
            parts.join(", ")
        })
        .collect())
}

/// Expand `{a|b}` wildcard choices up to [`DEFAULT_MAX_EXPANSIONS`], truncating on cap.
pub fn expand_single_line(text: &str) -> Vec<String> {
    expand_single_line_bounded(text, DEFAULT_MAX_EXPANSIONS).unwrap_or_else(|_| Vec::new())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn expands_nested_choices_cleanly() {
        let out = expand_single_line_bounded("1girl, {red|blue} {dress|skirt}", 16).unwrap();
        assert_eq!(
            out,
            vec![
                "1girl, red dress",
                "1girl, red skirt",
                "1girl, blue dress",
                "1girl, blue skirt",
            ]
        );
    }

    #[test]
    fn stops_cartesian_explosion_at_cap() {
        // 3^10 = 59_049 > DEFAULT_MAX_EXPANSIONS (10_000)
        let explosive = vec!["{a|b|c}"; 10].join(", ");
        let err = expand_single_line_bounded(&explosive, DEFAULT_MAX_EXPANSIONS).unwrap_err();
        assert!(err.contains("10000"), "{err}");

        let tight_err = expand_single_line_bounded("{a|b|c}, {d|e}", 4).unwrap_err();
        assert!(tight_err.contains("4"), "{tight_err}");
    }
}
