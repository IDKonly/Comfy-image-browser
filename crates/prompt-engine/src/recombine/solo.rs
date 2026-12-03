//! Whether a prompt means one girl and nobody else.
//!
//! The automatic screen counts a picture as failed when the tagger does not see a solo girl in
//! it. That is only a failure when the prompt asked for one. A prompt with a man in it, a pair,
//! or even part of someone else — a hand coming in from outside the frame, somebody groping,
//! somebody walking in — was never meant to be solo, and the tagger is right to say so. The
//! user checked the screen's first catch by eye: every picture they had kept among those it
//! flagged carried one of these tags, and once they were set aside not one flagged picture had
//! been kept.

use std::collections::BTreeSet;

/// Counts and pairings that put anyone else in the picture.
pub const OTHERS: &[&str] = &[
    "1boy",
    "2boys",
    "3boys",
    "4boys",
    "5boys",
    "6+boys",
    "multiple boys",
    "2girls",
    "3girls",
    "4girls",
    "5girls",
    "6+girls",
    "multiple girls",
    "hetero",
    "yuri",
    "yaoi",
    "couple",
    "group",
    "solo focus",
    "faceless male",
    "male focus",
    "penis",
    "multiple penises",
    "walk-in",
    "groping",
    "pov hands",
    "holding hands",
    "interlocked fingers",
    "headpat",
    "princess carry",
    "piggyback",
    // Not a person, but a second figure all the same: `1other` failed the solo judge in 95% of
    // the screening pictures that had it (conflict scan, 2026-10-05).
    "1other",
    "2others",
    "3others",
    "multiple others",
];

/// Phrases that describe part of someone else, wherever they sit in a tag.
pub const PARTS: &[&str] = &[
    "disembodied",
    "another's",
    "other's",
    "others'",
    "paizuri",
    "fellatio",
    "handjob",
    "footjob",
    "cunnilingus",
    "irrumatio",
    "kissing",
    "imminent penetration",
    "cum on",
    "cum in",
];

/// Whole words that mean a second person — `sex` in `sex from behind`, not in `sexy`.
pub const WORDS: &[&str] = &["sex", "kiss"];

/// Whether a normalized tag places someone besides the girl in frame.
pub fn is_companion_tag(tag: &str) -> bool {
    OTHERS.contains(&tag)
        || PARTS.iter().any(|p| tag.contains(p))
        || tag
            .split(|c: char| !c.is_alphanumeric())
            .any(|w| WORDS.contains(&w))
}

/// The tags in a prompt that bring somebody else into it.
pub fn others(tags: &BTreeSet<String>) -> Vec<&str> {
    tags.iter()
        .map(String::as_str)
        .filter(|t| is_companion_tag(t))
        .collect()
}

/// One girl, and nobody else: what the automatic screen can judge.
pub fn one_girl_alone(tags: &BTreeSet<String>) -> bool {
    tags.contains("1girl") && others(tags).is_empty()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn set(tags: &[&str]) -> BTreeSet<String> {
        tags.iter().map(|t| t.to_string()).collect()
    }

    #[test]
    fn a_hand_from_outside_the_frame_is_somebody_else() {
        // The three the user's own check turned up.
        for tag in ["disembodied hand", "groping", "walk-in"] {
            assert!(!one_girl_alone(&set(&["1girl", "solo", tag])), "{tag}");
        }
        assert!(!one_girl_alone(&set(&["1girl", "1boy", "hetero"])));
        assert!(!one_girl_alone(&set(&[
            "1girl",
            "grabbing another's breast"
        ])));
        assert!(!one_girl_alone(&set(&["1girl", "sex from behind"])));
    }

    #[test]
    fn a_girl_alone_is_one_girl_alone() {
        // `sexy` is not `sex`, and her own hand is not somebody else's.
        assert!(one_girl_alone(&set(&[
            "1girl",
            "solo",
            "smile",
            "sexy",
            "hand on own chest"
        ])));
        assert!(
            !one_girl_alone(&set(&["solo", "smile"])),
            "no girl asked for"
        );
    }
}
