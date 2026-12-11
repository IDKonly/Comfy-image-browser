//! Pure-Rust SSOT prompt post-processing engine for AI Composer (`Prompt Studio -> AI Composer`).
//!
//! Why this module exists:
//! - Applies configurable **Image Post-FX** tags (optical/film, lighting/particles, optional color/stylistic)
//!   and **Camera Framing & 3D Direction** randomization (`close-up` .. `very wide shot` + orthogonal
//!   Pitch/Yaw/Roll axes mixed at discrete `<= 1.5` ComfyUI weight ratios `1:1`, `1:2`, `1:3`, `2:3`)
//!   deterministically on top of raw ML-generated base prompts.
//! - Runs headless in `< 1ms` per 200-prompt batch with zero disk I/O so both `Generate` and instant
//!   `Re-roll` share identical rules, respect `Exclude` / `Workshop` bans, protect `Character` / `Include`
//!   tags, avoid cropping core scene acts, and auto-repair peripheral physical conflicts.

use std::collections::HashSet;

use rand::rngs::StdRng;
use rand::{Rng, SeedableRng};
use serde::{Deserialize, Serialize};

use crate::composer::resolve_effective_bans;
use crate::recombine::lexicon::{assign, Component, Region};
use crate::tagdict::normalize_tag;
use crate::workshop::filter::effective_partial_bans;
use crate::workshop::types::WildcardFilter;
use crate::workshop::utils::split_prompt_tags;

/// Ordered shot-distance catalog `(canonical_tag, ui_short_label)` from tightest close-up to widest zoom-out,
/// followed by the optional `lower body` framing.
pub const CAMERA_SHOT_CATALOG: &[(&str, &str)] = &[
    ("close-up", "Close-up"),
    ("portrait", "Portrait"),
    ("upper body", "Upper"),
    ("cowboy shot", "Cowboy"),
    ("full body", "Full"),
    ("wide shot", "Wide (Zoom out)"),
    ("very wide shot", "Very wide"),
    ("lower body", "Lower body"),
];

/// Default active shot-distance chips (excludes `lower body` to avoid unintentional face crops).
pub const DEFAULT_CAMERA_SHOTS: &[&str] = &[
    "close-up",
    "portrait",
    "upper body",
    "cowboy shot",
    "full body",
    "wide shot",
    "very wide shot",
];

const EXISTING_SHOT_TAGS: &[&str] = &[
    "close-up",
    "portrait",
    "upper body",
    "cowboy shot",
    "lower body",
    "full body",
    "wide shot",
    "very wide shot",
    "medium shot",
    "cropped legs",
    "cropped torso",
    "feet out of frame",
    "head out of frame",
];

const EXISTING_DIRECTION_TAGS: &[&str] = &[
    "from above",
    "from below",
    "straight-on",
    "from side",
    "from front",
    "profile",
    "from behind",
    "facing away",
    "facing viewer",
    "facing to the side",
    "dutch angle",
    "foreshortening",
    "perspective",
    "symmetry",
    "pov",
    "fisheye",
    "sideways",
    "upside-down",
];

const PITCH_TAGS: &[&str] = &["from above", "from below"];
const YAW_TAGS: &[&str] = &["straight-on", "from side", "profile", "from behind"];
const ROLL_BASE_TAGS: &[&str] = &["dutch angle", "foreshortening", "perspective", "symmetry"];
const ROLL_EXTREME_TAGS: &[&str] = &["pov", "fisheye", "sideways", "upside-down"];

const WIDE_FOOT_COMPATIBLE_SHOTS: &[&str] =
    &["full body", "wide shot", "very wide shot", "lower body"];
const FOOTJOB_COMPATIBLE_SHOTS: &[&str] = &["full body", "wide shot", "very wide shot"];
const TIGHT_HEAD_SHOTS: &[&str] = &["close-up", "portrait"];

const CORE_BODY_SEX_ACTS: &[&str] = &[
    "sex",
    "vaginal",
    "anal",
    "cunnilingus",
    "deep penetration",
    "mating press",
    "missionary",
    "doggystyle",
    "cowgirl position",
    "reverse cowgirl position",
    "clothed sex",
    "sex from behind",
    "double penetration",
    "spitroast",
    "tribadism",
    "standing sex",
    "spooning",
    "prone bone",
    "fingering",
    "masturbation",
    "footjob",
];

const FRONT_ONLY_EXPOSURE_TAGS: &[&str] = &[
    "cleavage",
    "collarbone",
    "navel",
    "stomach",
    "midriff",
    "underboob",
];

const FRONT_REQUIRED_PROTECTED_TAGS: &[&str] = &[
    "cleavage",
    "collarbone",
    "navel",
    "stomach",
    "midriff",
    "nipples",
    "underboob",
    "paizuri",
];

const BACK_ORIENTED_ACTS: &[&str] = &["sex from behind", "doggystyle", "prone bone"];

const FACE_EXPRESSION_AND_GAZE_TAGS: &[&str] = &[
    "smile",
    "light smile",
    "seductive smile",
    "grin",
    "smirk",
    "smug",
    "blush",
    "light blush",
    "nose blush",
    "pout",
    "frown",
    "open mouth",
    "parted lips",
    "tongue out",
    "wink",
    "one eye closed",
    "closed eyes",
    "crying",
    "tears",
    "looking at viewer",
    "eye contact",
    ":d",
    ":o",
    ":p",
    ":3",
];

const FEET_EXACT_TAGS: &[&str] = &[
    "barefoot",
    "toes",
    "soles",
    "feet",
    "foot focus",
    "toenails",
    "toenail polish",
    "no shoes",
];

const FOOTWEAR_HEADS: &[&str] = &[
    "shoes",
    "boots",
    "sneakers",
    "loafers",
    "high heels",
    "heels",
    "pumps",
    "sandals",
    "slippers",
    "uwabaki",
    "mary janes",
    "geta",
    "zouri",
    "flip-flops",
];

const LEGWEAR_HEADS: &[&str] = &[
    "socks",
    "kneehighs",
    "thighhighs",
    "over-kneehighs",
    "pantyhose",
    "tights",
    "stockings",
    "leg warmers",
    "legwarmers",
    "single thighhigh",
    "zettai ryouiki",
];

const PLAIN_BACKDROP_TAGS: &[&str] = &[
    "simple background",
    "white background",
    "grey background",
    "gray background",
    "black background",
    "transparent background",
    "gradient background",
    "two-tone background",
    "multicolored background",
    "pink background",
    "blue background",
    "red background",
    "yellow background",
    "green background",
    "purple background",
    "orange background",
    "brown background",
    "aqua background",
    "light blue background",
    "beige background",
];

const NIGHT_OR_DARK_TAGS: &[&str] = &[
    "night",
    "midnight",
    "night sky",
    "starry sky",
    "dark",
    "dim lighting",
];

const INDOOR_NO_SUN_PLACES: &[&str] = &["indoors", "bedroom", "bathroom", "locker room"];

const OUTDOOR_PLACES: &[&str] = &[
    "outdoors", "beach", "forest", "park", "field", "mountain", "ocean", "street",
];

const BRIGHT_DAY_TAGS: &[&str] = &[
    "day",
    "daytime",
    "sunlight",
    "dappled sunlight",
    "sunbeam",
    "overexposure",
];

const ALL_KNOWN_POST_FX_TAGS: &[&str] = &[
    "depth of field",
    "blurry background",
    "blurry foreground",
    "bokeh",
    "motion blur",
    "chromatic aberration",
    "lens flare",
    "bloom",
    "film grain",
    "vignette",
    "backlighting",
    "sidelighting",
    "underlighting",
    "dappled sunlight",
    "sunbeam",
    "window shadow",
    "light particles",
    "light rays",
    "colored shadow",
    "dim lighting",
    "overexposure",
    "monochrome",
    "greyscale",
    "sepia",
    "halftone",
    "screentones",
    "dithering",
    "glitch",
];

const DEFAULT_POST_FX_PROB: f32 = 0.60;
const DEFAULT_CAMERA_DIRECTION_PROB: f32 = 0.75;
const ONE_AXIS_PROB_THRESHOLD: f32 = 0.55;
const TWO_AXIS_PROB_THRESHOLD: f32 = 0.93;
const ONE_POST_FX_PROB_THRESHOLD: f32 = 0.65;

/// Discrete mixing ratios for 2-axis camera direction combinations (max tag weight `<= 1.5`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DirectionMixRatio {
    /// `1:1` -> `(1.0, 1.0)`
    OneToOne,
    /// `1:2` -> `(0.75, 1.5)`
    OneToTwo,
    /// `1:3` -> `(0.5, 1.5)`
    OneToThree,
    /// `2:3` -> `(1.0, 1.5)`
    TwoToThree,
}

impl DirectionMixRatio {
    pub const ALL: &'static [DirectionMixRatio] = &[
        DirectionMixRatio::OneToOne,
        DirectionMixRatio::OneToTwo,
        DirectionMixRatio::OneToThree,
        DirectionMixRatio::TwoToThree,
    ];

    /// Return `(minor_weight, major_weight)` with `major_weight <= 1.5`.
    pub const fn weights(self) -> (f32, f32) {
        match self {
            DirectionMixRatio::OneToOne => (1.0, 1.0),
            DirectionMixRatio::OneToTwo => (0.75, 1.5),
            DirectionMixRatio::OneToThree => (0.5, 1.5),
            DirectionMixRatio::TwoToThree => (1.0, 1.5),
        }
    }
}

const THREE_AXIS_WEIGHT_TRIPLES: &[(f32, f32, f32)] = &[
    (1.0, 1.0, 1.0),
    (1.5, 1.0, 0.75),
    (1.5, 0.75, 0.5),
    (1.5, 1.0, 0.5),
];

/// Configuration for AI Composer pure-Rust prompt post-processing.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct ComposerPostProcessOptions {
    pub post_fx_enabled: bool,
    pub post_fx_prob: f32,
    pub post_fx_optical: bool,
    pub post_fx_lighting: bool,
    pub post_fx_color: bool,
    pub camera_enabled: bool,
    pub camera_shots: Vec<String>,
    pub camera_direction_prob: f32,
    pub camera_extreme_enabled: bool,
}

impl Default for ComposerPostProcessOptions {
    fn default() -> Self {
        Self {
            post_fx_enabled: false,
            post_fx_prob: DEFAULT_POST_FX_PROB,
            post_fx_optical: true,
            post_fx_lighting: true,
            post_fx_color: false,
            camera_enabled: false,
            camera_shots: DEFAULT_CAMERA_SHOTS
                .iter()
                .map(|s| (*s).to_string())
                .collect(),
            camera_direction_prob: DEFAULT_CAMERA_DIRECTION_PROB,
            camera_extreme_enabled: false,
        }
    }
}

impl ComposerPostProcessOptions {
    /// True when Image Post-FX is enabled with a non-zero probability and at least one category.
    pub fn is_post_fx_active(&self) -> bool {
        self.post_fx_enabled
            && self.post_fx_prob > 0.0
            && (self.post_fx_optical || self.post_fx_lighting || self.post_fx_color)
    }

    /// Return deduplicated canonical shot tags matching [`CAMERA_SHOT_CATALOG`] in catalog order.
    pub fn active_canonical_shots(&self) -> Vec<&'static str> {
        let requested: HashSet<String> = self
            .camera_shots
            .iter()
            .map(|s| normalize_tag(s))
            .filter(|s| !s.is_empty())
            .collect();
        CAMERA_SHOT_CATALOG
            .iter()
            .filter_map(|(tag, _)| requested.contains(*tag).then_some(*tag))
            .collect()
    }

    /// True when Camera Framing/Direction post-processing is enabled and can modify shot or direction.
    pub fn is_camera_active(&self) -> bool {
        self.camera_enabled
            && (!self.active_canonical_shots().is_empty() || self.camera_direction_prob > 0.0)
    }

    /// True when either Post-FX or Camera post-processing is active.
    pub fn is_active(&self) -> bool {
        self.is_post_fx_active() || self.is_camera_active()
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum PostFxSubFamily {
    DofBlur,
    MotionBlur,
    OpticalLens,
    LightDir,
    Sunlight,
    WindowLight,
    Atmosphere,
    ColorTone,
    ScreenStyle,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum DirectionAxis {
    Pitch,
    Yaw,
    Roll,
}

struct BanMatcher {
    exact: HashSet<String>,
    partial: Vec<String>,
    simple_mode: bool,
    simple_exclusions: Vec<String>,
    exceptions: HashSet<String>,
}

impl BanMatcher {
    fn new(explicit_ban: &str, workshop_filter: Option<&WildcardFilter>) -> Self {
        let exact: HashSet<String> = resolve_effective_bans(workshop_filter, explicit_ban)
            .into_iter()
            .collect();
        let (partial, simple_mode, simple_exclusions, exceptions) =
            if let Some(wf) = workshop_filter {
                let partial = effective_partial_bans(wf);
                let exceptions: HashSet<String> = wf
                    .exceptions
                    .iter()
                    .map(|s| normalize_tag(s))
                    .filter(|s| !s.is_empty())
                    .collect();
                let simple_exclusions = if wf.simple_mode {
                    wf.simple_exclusions
                        .iter()
                        .map(|s| {
                            let norm = normalize_tag(s);
                            if norm.is_empty() {
                                s.trim().to_lowercase()
                            } else {
                                norm
                            }
                        })
                        .filter(|s| !s.is_empty())
                        .collect()
                } else {
                    Vec::new()
                };
                (partial, wf.simple_mode, simple_exclusions, exceptions)
            } else {
                (Vec::new(), false, Vec::new(), HashSet::new())
            };

        Self {
            exact,
            partial,
            simple_mode,
            simple_exclusions,
            exceptions,
        }
    }

    fn is_banned(&self, norm_tag: &str) -> bool {
        if self.exact.contains(norm_tag) {
            return true;
        }
        if self.exceptions.contains(norm_tag) {
            return false;
        }
        if self.simple_mode {
            return self
                .simple_exclusions
                .iter()
                .any(|ex| norm_tag == ex || norm_tag.contains(ex.as_str()));
        }
        self.partial.iter().any(|p| norm_tag.contains(p.as_str()))
    }
}

/// Unwrap an optional ComfyUI `(tag:weight)` attention wrapper around a single prompt token.
///
/// Returns `(inner_tag_str, Some(weight))` when `raw` is a balanced `(inner:finite_float)` token,
/// otherwise `(raw.trim(), None)`.
pub fn unwrap_weighted_tag(raw: &str) -> (&str, Option<f32>) {
    let trimmed = raw.trim();
    if trimmed.len() >= 4 && trimmed.starts_with('(') && trimmed.ends_with(')') {
        let inner = &trimmed[1..trimmed.len() - 1];
        if let Some((tag_part, weight_part)) = inner.rsplit_once(':') {
            let tag_trim = tag_part.trim();
            let weight_trim = weight_part.trim();
            if !tag_trim.is_empty() && !weight_trim.is_empty() {
                if let Ok(weight) = weight_trim.parse::<f32>() {
                    if weight.is_finite() {
                        return (tag_trim, Some(weight));
                    }
                }
            }
        }
    }
    (trimmed, None)
}

/// Format a direction tag with a discrete ComfyUI weight (`1.0` omits parentheses).
pub fn format_weighted_tag(tag: &str, weight: f32) -> String {
    if (weight - 1.0).abs() < 1e-4 {
        tag.to_string()
    } else if (weight - 1.5).abs() < 1e-4 {
        format!("({tag}:1.5)")
    } else if (weight - 0.75).abs() < 1e-4 {
        format!("({tag}:0.75)")
    } else if (weight - 0.5).abs() < 1e-4 {
        format!("({tag}:0.5)")
    } else {
        format!("({tag}:{weight:.2})")
    }
}

fn normalized_base_tag(raw: &str) -> String {
    let (inner, _) = unwrap_weighted_tag(raw);
    normalize_tag(inner)
}

fn ends_with_head(norm: &str, heads: &[&str]) -> bool {
    heads.iter().any(|head| {
        norm == *head
            || norm
                .strip_suffix(head)
                .is_some_and(|prefix| prefix.ends_with(' '))
    })
}

fn is_peripheral_feet_tag(norm: &str) -> bool {
    FEET_EXACT_TAGS.contains(&norm)
        || ends_with_head(norm, FOOTWEAR_HEADS)
        || assign(norm, None).region == Region::Feet
}

fn is_peripheral_legwear_tag(norm: &str) -> bool {
    ends_with_head(norm, LEGWEAR_HEADS)
}

fn is_plain_backdrop_tag(norm: &str) -> bool {
    PLAIN_BACKDROP_TAGS.contains(&norm)
}

fn is_face_protected_tag(norm: &str) -> bool {
    FACE_EXPRESSION_AND_GAZE_TAGS.contains(&norm)
        || norm.ends_with(" eyes")
        || norm.ends_with(" hair")
        || matches!(
            assign(norm, None).region,
            Region::Eyes | Region::Face | Region::Mouth | Region::Hair | Region::Head
        )
}

fn is_lower_body_protected_tag(norm: &str) -> bool {
    norm == "lower body" || is_peripheral_feet_tag(norm) || is_peripheral_legwear_tag(norm)
}

fn is_preamble_component(norm: &str) -> bool {
    if ALL_KNOWN_POST_FX_TAGS.contains(&norm)
        || EXISTING_SHOT_TAGS.contains(&norm)
        || EXISTING_DIRECTION_TAGS.contains(&norm)
    {
        return false;
    }
    matches!(
        assign(norm, None).component,
        Component::Quality | Component::Cast | Component::Character | Component::Unclassified
    )
}

fn sample_camera_shot(
    active_shots: &[&'static str],
    base_norms: &HashSet<String>,
    protected: &HashSet<String>,
    bans: &BanMatcher,
    rng: &mut StdRng,
) -> Option<&'static str> {
    if active_shots.is_empty() {
        return None;
    }
    if active_shots.len() == 1 {
        let pinned = active_shots[0];
        return (!bans.is_banned(pinned)).then_some(pinned);
    }

    let mut candidates: Vec<&'static str> = active_shots
        .iter()
        .copied()
        .filter(|shot| !bans.is_banned(shot))
        .collect();
    if candidates.is_empty() {
        return None;
    }

    // 1. Protect user `Include`/`Character` lower-body & feet requirements.
    if protected.iter().any(|t| is_lower_body_protected_tag(t)) {
        let wide_only: Vec<&'static str> = candidates
            .iter()
            .copied()
            .filter(|s| WIDE_FOOT_COMPATIBLE_SHOTS.contains(s))
            .collect();
        if !wide_only.is_empty() {
            candidates = wide_only;
        }
    }

    // 2. Protect face/head tags from `lower body` crop.
    if protected.iter().any(|t| is_face_protected_tag(t)) {
        let non_lower: Vec<&'static str> = candidates
            .iter()
            .copied()
            .filter(|s| *s != "lower body")
            .collect();
        if !non_lower.is_empty() {
            candidates = non_lower;
        }
    }

    // 3. Avoid cropping core groin/full-body sex acts in random shot mode.
    if base_norms.contains("footjob") {
        let full_only: Vec<&'static str> = candidates
            .iter()
            .copied()
            .filter(|s| FOOTJOB_COMPATIBLE_SHOTS.contains(s))
            .collect();
        if !full_only.is_empty() {
            candidates = full_only;
        }
    } else if base_norms
        .iter()
        .any(|t| CORE_BODY_SEX_ACTS.contains(&t.as_str()))
    {
        let non_tight: Vec<&'static str> = candidates
            .iter()
            .copied()
            .filter(|s| !TIGHT_HEAD_SHOTS.contains(s))
            .collect();
        if !non_tight.is_empty() {
            candidates = non_tight;
        }
    }

    let ix = rng.gen_range(0..candidates.len());
    Some(candidates[ix])
}

fn sample_camera_directions(
    opts: &ComposerPostProcessOptions,
    base_norms: &HashSet<String>,
    protected: &HashSet<String>,
    bans: &BanMatcher,
    rng: &mut StdRng,
) -> (Vec<&'static str>, Vec<String>) {
    let prob = opts.camera_direction_prob.clamp(0.0, 1.0);
    if prob <= 0.0 || rng.gen::<f32>() >= prob {
        return (Vec::new(), Vec::new());
    }

    let pitch_pool: Vec<&'static str> = PITCH_TAGS
        .iter()
        .copied()
        .filter(|t| !bans.is_banned(t))
        .collect();

    let protect_front = protected
        .iter()
        .any(|t| FRONT_REQUIRED_PROTECTED_TAGS.contains(&t.as_str()));
    let back_oriented_scene = base_norms
        .iter()
        .any(|t| BACK_ORIENTED_ACTS.contains(&t.as_str()));

    let mut yaw_pool: Vec<&'static str> = YAW_TAGS
        .iter()
        .copied()
        .filter(|t| !bans.is_banned(t))
        .filter(|t| !(protect_front && *t == "from behind"))
        .collect();
    if back_oriented_scene {
        let without_front: Vec<&'static str> = yaw_pool
            .iter()
            .copied()
            .filter(|t| *t != "straight-on")
            .collect();
        if !without_front.is_empty() {
            yaw_pool = without_front;
        }
    }

    let mut roll_pool: Vec<&'static str> = ROLL_BASE_TAGS
        .iter()
        .copied()
        .filter(|t| !bans.is_banned(t))
        .collect();
    if opts.camera_extreme_enabled {
        roll_pool.extend(
            ROLL_EXTREME_TAGS
                .iter()
                .copied()
                .filter(|t| !bans.is_banned(t)),
        );
    }

    let mut available_axes = Vec::new();
    if !pitch_pool.is_empty() {
        available_axes.push(DirectionAxis::Pitch);
    }
    if !yaw_pool.is_empty() {
        available_axes.push(DirectionAxis::Yaw);
    }
    if !roll_pool.is_empty() {
        available_axes.push(DirectionAxis::Roll);
    }
    if available_axes.is_empty() {
        return (Vec::new(), Vec::new());
    }

    let r = rng.gen::<f32>();
    let target_axes = if r < ONE_AXIS_PROB_THRESHOLD {
        1
    } else if r < TWO_AXIS_PROB_THRESHOLD {
        2
    } else {
        3
    }
    .min(available_axes.len());

    // Fisher-Yates shuffle on up to 3 items to select `target_axes` orthogonal axes.
    for i in (1..available_axes.len()).rev() {
        let j = rng.gen_range(0..=i);
        available_axes.swap(i, j);
    }
    let selected_axes = &available_axes[..target_axes];

    let chosen_pitch = selected_axes
        .contains(&DirectionAxis::Pitch)
        .then(|| pitch_pool[rng.gen_range(0..pitch_pool.len())]);
    let chosen_yaw = selected_axes
        .contains(&DirectionAxis::Yaw)
        .then(|| yaw_pool[rng.gen_range(0..yaw_pool.len())]);

    let chosen_roll = if selected_axes.contains(&DirectionAxis::Roll) {
        let compatible_roll: Vec<&'static str> = roll_pool
            .into_iter()
            .filter(|tag| {
                if chosen_yaw == Some("straight-on")
                    && (*tag == "dutch angle" || *tag == "sideways")
                {
                    return false;
                }
                if matches!(chosen_yaw, Some("from side" | "profile")) && *tag == "symmetry" {
                    return false;
                }
                if chosen_pitch.is_some() && *tag == "upside-down" {
                    return false;
                }
                true
            })
            .collect();
        if compatible_roll.is_empty() {
            None
        } else {
            Some(compatible_roll[rng.gen_range(0..compatible_roll.len())])
        }
    } else {
        None
    };

    let mut raw_tags = Vec::with_capacity(3);
    if let Some(p) = chosen_pitch {
        raw_tags.push(p);
    }
    if let Some(y) = chosen_yaw {
        raw_tags.push(y);
    }
    if let Some(rl) = chosen_roll {
        raw_tags.push(rl);
    }

    let formatted = format_direction_weights(&raw_tags, rng);
    (raw_tags, formatted)
}

fn format_direction_weights(raw_tags: &[&'static str], rng: &mut StdRng) -> Vec<String> {
    match raw_tags.len() {
        0 => Vec::new(),
        1 => vec![format_weighted_tag(raw_tags[0], 1.0)],
        2 => {
            let ratio = DirectionMixRatio::ALL[rng.gen_range(0..DirectionMixRatio::ALL.len())];
            let (minor, major) = ratio.weights();
            let (w0, w1) = if rng.gen_bool(0.5) {
                (major, minor)
            } else {
                (minor, major)
            };
            vec![
                format_weighted_tag(raw_tags[0], w0),
                format_weighted_tag(raw_tags[1], w1),
            ]
        }
        _ => {
            let (a, b, c) =
                THREE_AXIS_WEIGHT_TRIPLES[rng.gen_range(0..THREE_AXIS_WEIGHT_TRIPLES.len())];
            let mut weights = [a, b, c];
            for i in (1..weights.len()).rev() {
                let j = rng.gen_range(0..=i);
                weights.swap(i, j);
            }
            raw_tags
                .iter()
                .zip(weights.iter())
                .map(|(tag, &w)| format_weighted_tag(tag, w))
                .collect()
        }
    }
}

fn sample_post_fx_tags(
    opts: &ComposerPostProcessOptions,
    scene_norms: &HashSet<String>,
    bans: &BanMatcher,
    rng: &mut StdRng,
) -> Vec<&'static str> {
    if !opts.is_post_fx_active() {
        return Vec::new();
    }
    let prob = opts.post_fx_prob.clamp(0.0, 1.0);
    if rng.gen::<f32>() >= prob {
        return Vec::new();
    }

    let has_plain_bg = scene_norms.iter().any(|t| is_plain_backdrop_tag(t));
    let has_night_or_dark = scene_norms
        .iter()
        .any(|t| NIGHT_OR_DARK_TAGS.contains(&t.as_str()));
    let has_window = scene_norms.contains("window");
    let has_indoor_no_sun = !has_window
        && scene_norms
            .iter()
            .any(|t| INDOOR_NO_SUN_PLACES.contains(&t.as_str()));
    let has_outdoor_no_window = !has_window
        && scene_norms
            .iter()
            .any(|t| OUTDOOR_PLACES.contains(&t.as_str()));
    let has_bright_day = scene_norms
        .iter()
        .any(|t| BRIGHT_DAY_TAGS.contains(&t.as_str()));

    let mut candidates: Vec<(&'static str, PostFxSubFamily)> = Vec::new();

    if opts.post_fx_optical {
        if !has_plain_bg {
            for tag in [
                "depth of field",
                "blurry background",
                "blurry foreground",
                "bokeh",
            ] {
                candidates.push((tag, PostFxSubFamily::DofBlur));
            }
        }
        candidates.push(("motion blur", PostFxSubFamily::MotionBlur));
        for tag in [
            "chromatic aberration",
            "lens flare",
            "bloom",
            "film grain",
            "vignette",
        ] {
            candidates.push((tag, PostFxSubFamily::OpticalLens));
        }
    }

    if opts.post_fx_lighting {
        for tag in ["backlighting", "sidelighting", "underlighting"] {
            candidates.push((tag, PostFxSubFamily::LightDir));
        }
        if !has_night_or_dark && !has_indoor_no_sun {
            for tag in ["dappled sunlight", "sunbeam"] {
                candidates.push((tag, PostFxSubFamily::Sunlight));
            }
        }
        if !has_outdoor_no_window {
            candidates.push(("window shadow", PostFxSubFamily::WindowLight));
        }
        for tag in ["light particles", "light rays", "colored shadow"] {
            candidates.push((tag, PostFxSubFamily::Atmosphere));
        }
        if !has_bright_day {
            candidates.push(("dim lighting", PostFxSubFamily::Atmosphere));
        }
        if !has_night_or_dark {
            candidates.push(("overexposure", PostFxSubFamily::Atmosphere));
        }
    }

    if opts.post_fx_color {
        for tag in ["monochrome", "greyscale", "sepia"] {
            candidates.push((tag, PostFxSubFamily::ColorTone));
        }
        for tag in ["halftone", "screentones", "dithering", "glitch"] {
            candidates.push((tag, PostFxSubFamily::ScreenStyle));
        }
    }

    candidates.retain(|(tag, _)| !scene_norms.contains(*tag) && !bans.is_banned(tag));
    if candidates.is_empty() {
        return Vec::new();
    }

    let target_count = if rng.gen::<f32>() < ONE_POST_FX_PROB_THRESHOLD {
        1
    } else {
        2
    };

    let (first_tag, first_family) = candidates[rng.gen_range(0..candidates.len())];
    let mut picked = vec![first_tag];

    if target_count == 2 {
        let second_pool: Vec<&'static str> = candidates
            .into_iter()
            .filter(|(tag, fam)| {
                *fam != first_family
                    && *tag != first_tag
                    && !((first_tag == "dim lighting" && *tag == "overexposure")
                        || (first_tag == "overexposure" && *tag == "dim lighting"))
            })
            .map(|(tag, _)| tag)
            .collect();
        if !second_pool.is_empty() {
            picked.push(second_pool[rng.gen_range(0..second_pool.len())]);
        }
    }

    picked
}

fn post_process_one(
    base_prompt: &str,
    opts: &ComposerPostProcessOptions,
    active_shots: &[&'static str],
    protected: &HashSet<String>,
    bans: &BanMatcher,
    rng: &mut StdRng,
) -> String {
    let raw_tokens = split_prompt_tags(base_prompt);
    if raw_tokens.is_empty() {
        return String::new();
    }

    let base_pairs: Vec<(String, String)> = raw_tokens
        .into_iter()
        .filter_map(|raw| {
            let trimmed = raw.trim().to_string();
            let norm = normalized_base_tag(&trimmed);
            (!trimmed.is_empty() && !norm.is_empty()).then_some((trimmed, norm))
        })
        .collect();
    let base_norms: HashSet<String> = base_pairs.iter().map(|(_, n)| n.clone()).collect();

    let chosen_shot = if opts.camera_enabled && !active_shots.is_empty() {
        sample_camera_shot(active_shots, &base_norms, protected, bans, rng)
    } else {
        None
    };

    let strip_directions = opts.camera_enabled && opts.camera_direction_prob > 0.0;
    let (chosen_raw_dirs, formatted_dirs) = if strip_directions {
        sample_camera_directions(opts, &base_norms, protected, bans, rng)
    } else {
        (Vec::new(), Vec::new())
    };

    // Strip superseded camera tags and apply hybrid peripheral conflict auto-repair.
    let mut surviving: Vec<(String, String)> = base_pairs
        .into_iter()
        .filter(|(_, norm)| {
            if protected.contains(norm) {
                return true;
            }
            if chosen_shot.is_some() && EXISTING_SHOT_TAGS.contains(&norm.as_str()) {
                return false;
            }
            if strip_directions && EXISTING_DIRECTION_TAGS.contains(&norm.as_str()) {
                return false;
            }
            true
        })
        .collect();

    if let Some(shot) = chosen_shot {
        surviving.retain(|(_, norm)| {
            if protected.contains(norm) {
                return true;
            }
            match shot {
                "close-up" | "portrait" => {
                    !is_peripheral_feet_tag(norm) && !is_peripheral_legwear_tag(norm)
                }
                "upper body" | "cowboy shot" => !is_peripheral_feet_tag(norm),
                "lower body" => !FACE_EXPRESSION_AND_GAZE_TAGS.contains(&norm.as_str()),
                _ => true,
            }
        });
    }

    let has_from_behind = chosen_raw_dirs.contains(&"from behind")
        || surviving
            .iter()
            .any(|(_, n)| n == "from behind" || n == "facing away");
    let has_from_below = chosen_raw_dirs.contains(&"from below");
    let has_straight_on = chosen_raw_dirs.contains(&"straight-on");

    surviving.retain(|(_, norm)| {
        if protected.contains(norm) {
            return true;
        }
        if has_from_behind && FRONT_ONLY_EXPOSURE_TAGS.contains(&norm.as_str()) {
            return false;
        }
        if has_from_below && norm == "looking up" {
            return false;
        }
        if has_straight_on
            && matches!(
                norm.as_str(),
                "looking back" | "looking away" | "looking to the side"
            )
        {
            return false;
        }
        true
    });

    let surviving_norms: HashSet<String> = surviving.iter().map(|(_, n)| n.clone()).collect();
    let inject_looking_back = has_from_behind
        && !surviving_norms.contains("looking back")
        && !surviving_norms.contains("looking over shoulder")
        && !bans.is_banned("looking back")
        && surviving_norms
            .iter()
            .any(|n| FACE_EXPRESSION_AND_GAZE_TAGS.contains(&n.as_str()));

    let mut scene_for_fx = surviving_norms.clone();
    if let Some(shot) = chosen_shot {
        scene_for_fx.insert(shot.to_string());
    }
    for dir in &chosen_raw_dirs {
        scene_for_fx.insert((*dir).to_string());
    }
    if inject_looking_back {
        scene_for_fx.insert("looking back".to_string());
    }

    let post_fx_tags = sample_post_fx_tags(opts, &scene_for_fx, bans, rng);

    // Compute preamble anchor (`Quality | Cast | Character | leading Unclassified`).
    let mut anchor = 0usize;
    while anchor < surviving.len() && is_preamble_component(&surviving[anchor].1) {
        anchor += 1;
    }

    let mut out: Vec<String> = Vec::with_capacity(surviving.len() + 6);
    let mut emitted_norms: HashSet<String> = HashSet::with_capacity(surviving.len() + 6);

    let mut push_unique = |display: String, norm: String| {
        if emitted_norms.insert(norm) {
            out.push(display);
        }
    };

    // 1. Preamble (Cast + Character)
    for (raw, norm) in &surviving[..anchor] {
        push_unique(raw.clone(), norm.clone());
    }

    // 2. Camera block (distance + weighted directions + looking back repair)
    if let Some(shot) = chosen_shot {
        push_unique(shot.to_string(), shot.to_string());
    }
    for (raw_dir, fmt_dir) in chosen_raw_dirs.iter().zip(formatted_dirs) {
        push_unique(fmt_dir, (*raw_dir).to_string());
    }
    if inject_looking_back {
        push_unique("looking back".to_string(), "looking back".to_string());
    }

    // 3. Remaining scene body
    for (raw, norm) in &surviving[anchor..] {
        push_unique(raw.clone(), norm.clone());
    }

    // 4. Tail Post-FX tags
    for fx in post_fx_tags {
        push_unique(fx.to_string(), fx.to_string());
    }

    out.join(", ")
}

/// Apply configured Post-FX and Camera Framing/Direction post-processing across a batch of prompts.
///
/// Pure, deterministic when `seed` is `Some`, and performs zero disk I/O.
pub fn post_process_prompts(
    base_prompts: &[String],
    opts: &ComposerPostProcessOptions,
    character: &str,
    must: &str,
    explicit_ban: &str,
    workshop_filter: Option<&WildcardFilter>,
    seed: Option<u64>,
) -> Vec<String> {
    if !opts.is_active() || base_prompts.is_empty() {
        return base_prompts.to_vec();
    }

    let active_shots = opts.active_canonical_shots();
    let protected: HashSet<String> = split_prompt_tags(character)
        .into_iter()
        .chain(split_prompt_tags(must))
        .map(|t| normalized_base_tag(&t))
        .filter(|t| !t.is_empty())
        .collect();
    let bans = BanMatcher::new(explicit_ban, workshop_filter);

    let mut rng = match seed {
        Some(s) => StdRng::seed_from_u64(s),
        None => StdRng::from_entropy(),
    };

    base_prompts
        .iter()
        .map(|p| post_process_one(p, opts, &active_shots, &protected, &bans, &mut rng))
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn all_camera_opts() -> ComposerPostProcessOptions {
        ComposerPostProcessOptions {
            post_fx_enabled: false,
            camera_enabled: true,
            camera_shots: DEFAULT_CAMERA_SHOTS
                .iter()
                .map(|s| (*s).to_string())
                .collect(),
            camera_direction_prob: 1.0,
            camera_extreme_enabled: false,
            ..Default::default()
        }
    }

    #[test]
    fn inactive_options_return_base_prompts_verbatim() {
        let base = vec![
            "1girl, solo, hatsune miku, aqua hair, cowboy shot, smile".to_string(),
            "1girl, 1boy, hetero, indoors, sitting".to_string(),
        ];
        let opts = ComposerPostProcessOptions::default();
        assert!(!opts.is_active());
        let out = post_process_prompts(&base, &opts, "", "", "", None, Some(42));
        assert_eq!(out, base);
    }

    #[test]
    fn token_placement_puts_camera_after_cast_and_character_and_post_fx_at_tail() {
        let base = vec![
            "1girl, solo, hatsune miku, aqua hair, twintails, cowboy shot, sitting, school uniform, classroom, smile"
                .to_string(),
        ];
        let opts = ComposerPostProcessOptions {
            post_fx_enabled: true,
            post_fx_prob: 1.0,
            post_fx_optical: true,
            post_fx_lighting: true,
            post_fx_color: false,
            camera_enabled: true,
            camera_shots: vec!["close-up".to_string()],
            camera_direction_prob: 1.0,
            camera_extreme_enabled: false,
        };
        let out = post_process_prompts(&base, &opts, "", "", "", None, Some(7));
        let tokens = split_prompt_tags(&out[0]);
        let norms: Vec<String> = tokens.iter().map(|t| normalized_base_tag(t)).collect();

        let twintails_ix = norms.iter().position(|t| t == "twintails").unwrap();
        let closeup_ix = norms.iter().position(|t| t == "close-up").unwrap();
        let sitting_ix = norms.iter().position(|t| t == "sitting").unwrap();
        assert_eq!(
            closeup_ix,
            twintails_ix + 1,
            "camera shot must appear immediately after Cast + Character preamble: {norms:?}"
        );
        assert!(
            closeup_ix < sitting_ix,
            "camera block must precede scene/pose tags: {norms:?}"
        );
        assert!(!norms.contains(&"cowboy shot".to_string()));

        let last = norms.last().unwrap();
        assert!(
            ALL_KNOWN_POST_FX_TAGS.contains(&last.as_str()),
            "Post-FX tag must be placed at the tail of the prompt: {norms:?}"
        );

        // Also verify real V3 corpus line ordering with an unclassified character name mid-preamble.
        let v3_line = vec![
            "1girl, solo, breasts, large breasts, mori calliope, pink eyes, thighs, full body, jacket, smile"
                .to_string(),
        ];
        let v3_out = post_process_prompts(&v3_line, &opts, "", "", "", None, Some(9));
        let v3_norms: Vec<String> = split_prompt_tags(&v3_out[0])
            .iter()
            .map(|t| normalized_base_tag(t))
            .collect();
        let thighs_ix = v3_norms.iter().position(|t| t == "thighs").unwrap();
        let shot_ix = v3_norms.iter().position(|t| t == "close-up").unwrap();
        let jacket_ix = v3_norms.iter().position(|t| t == "jacket").unwrap();
        assert_eq!(shot_ix, thighs_ix + 1);
        assert!(shot_ix < jacket_ix);
    }

    #[test]
    fn camera_shot_pinning_randomizing_and_keep_base_behave_as_specified() {
        let base =
            vec!["1girl, solo, blonde hair, cowboy shot, standing, outdoors".to_string(); 40];

        // Single chip pins 100% of batch.
        let pinned_opts = ComposerPostProcessOptions {
            camera_enabled: true,
            camera_shots: vec!["wide shot".to_string()],
            camera_direction_prob: 0.0,
            ..Default::default()
        };
        let pinned = post_process_prompts(&base, &pinned_opts, "", "", "", None, Some(101));
        for p in &pinned {
            let norms: Vec<String> = split_prompt_tags(p)
                .iter()
                .map(|t| normalized_base_tag(t))
                .collect();
            assert!(norms.contains(&"wide shot".to_string()));
            assert!(!norms.contains(&"cowboy shot".to_string()));
        }

        // Multiple chips vary across prompts.
        let multi_opts = ComposerPostProcessOptions {
            camera_enabled: true,
            camera_shots: vec!["close-up".into(), "full body".into(), "wide shot".into()],
            camera_direction_prob: 0.0,
            ..Default::default()
        };
        let multi = post_process_prompts(&base, &multi_opts, "", "", "", None, Some(202));
        let seen_shots: HashSet<String> = multi
            .iter()
            .filter_map(|p| {
                split_prompt_tags(p)
                    .into_iter()
                    .map(|t| normalized_base_tag(&t))
                    .find(|t| ["close-up", "full body", "wide shot"].contains(&t.as_str()))
            })
            .collect();
        assert!(
            seen_shots.len() >= 2,
            "multiple active chips must randomize shots: {seen_shots:?}"
        );

        // Zero active chips preserves base framing when direction is active.
        let keep_base_opts = ComposerPostProcessOptions {
            camera_enabled: true,
            camera_shots: Vec::new(),
            camera_direction_prob: 1.0,
            ..Default::default()
        };
        let kept = post_process_prompts(&base, &keep_base_opts, "", "", "", None, Some(303));
        for p in &kept {
            assert!(
                p.contains("cowboy shot"),
                "0 chips must preserve base shot: {p}"
            );
        }
    }

    #[test]
    fn orthogonal_direction_invariants_and_discrete_weight_ratios_hold_across_500_trials() {
        let base = vec!["1girl, solo, blue eyes, sitting, outdoors".to_string(); 500];
        let opts = all_camera_opts();
        let out = post_process_prompts(&base, &opts, "", "", "", None, Some(2026));

        let mut saw_two_axis_ratio = false;
        let allowed_weights = [0.5_f32, 0.75, 1.0, 1.5];

        for prompt in &out {
            let tokens = split_prompt_tags(prompt);
            let mut dir_tokens: Vec<(String, f32)> = Vec::new();
            for raw in &tokens {
                let (inner, w) = unwrap_weighted_tag(raw);
                let norm = normalize_tag(inner);
                if EXISTING_DIRECTION_TAGS.contains(&norm.as_str()) {
                    if let Some(weight) = w {
                        assert!(
                            (weight - 1.0).abs() > 1e-4,
                            "1.0 weight must omit parens/colon: {raw}"
                        );
                        assert!(weight <= 1.5 + 1e-6, "weight exceeded 1.5: {raw}");
                        assert!(
                            allowed_weights.iter().any(|aw| (aw - weight).abs() < 1e-4),
                            "unexpected weight value: {raw}"
                        );
                    }
                    dir_tokens.push((norm, w.unwrap_or(1.0)));
                }
            }

            let dir_names: HashSet<&str> = dir_tokens.iter().map(|(n, _)| n.as_str()).collect();
            // Pitch mutual exclusion
            assert!(!(dir_names.contains("from above") && dir_names.contains("from below")));
            // Yaw mutual exclusion
            let yaw_cnt = YAW_TAGS.iter().filter(|t| dir_names.contains(**t)).count();
            assert!(yaw_cnt <= 1, "multiple yaw tags co-occurred: {dir_names:?}");
            // Cross-axis compatibility
            assert!(!(dir_names.contains("straight-on") && dir_names.contains("dutch angle")));
            assert!(
                !(dir_names.contains("symmetry")
                    && (dir_names.contains("from side")
                        || dir_names.contains("profile")
                        || dir_names.contains("dutch angle")))
            );
            // Extreme tags excluded when `camera_extreme_enabled == false`
            for extreme in ROLL_EXTREME_TAGS {
                assert!(
                    !dir_names.contains(extreme),
                    "extreme tag `{extreme}` leaked when disabled: {prompt}"
                );
            }

            if dir_tokens.len() == 2 {
                let (w0, w1) = (dir_tokens[0].1, dir_tokens[1].1);
                let (lo, hi) = if w0 <= w1 { (w0, w1) } else { (w1, w0) };
                let valid_pair = [(1.0, 1.0), (0.75, 1.5), (0.5, 1.5), (1.0, 1.5)]
                    .iter()
                    .any(|(a, b)| (lo - a).abs() < 1e-4 && (hi - b).abs() < 1e-4);
                assert!(
                    valid_pair,
                    "2-axis weights must match 1:1 / 1:2 / 1:3 / 2:3: {dir_tokens:?}"
                );
                if (hi - 1.5).abs() < 1e-4 {
                    saw_two_axis_ratio = true;
                }
            }
        }
        assert!(
            saw_two_axis_ratio,
            "expected weighted 2-axis combinations across 500 trials"
        );

        // Verify extreme tags DO appear when `camera_extreme_enabled == true`.
        let mut extreme_opts = opts;
        extreme_opts.camera_extreme_enabled = true;
        let extreme_out = post_process_prompts(&base, &extreme_opts, "", "", "", None, Some(4096));
        let saw_extreme = extreme_out.iter().any(|p| {
            split_prompt_tags(p).iter().any(|raw| {
                let norm = normalized_base_tag(raw);
                ROLL_EXTREME_TAGS.contains(&norm.as_str())
            })
        });
        assert!(
            saw_extreme,
            "expected extreme tags to appear when camera_extreme_enabled == true"
        );
    }

    #[test]
    fn hybrid_conflict_auto_repair_protects_include_and_core_acts_and_repairs_peripherals() {
        // 1. Pinned `close-up` drops peripheral footwear & thighhighs.
        let base = vec![
            "1girl, solo, blonde hair, full body, white shirt, black thighhighs, black loafers, barefoot, smile"
                .to_string(),
        ];
        let closeup_opts = ComposerPostProcessOptions {
            camera_enabled: true,
            camera_shots: vec!["close-up".into()],
            camera_direction_prob: 0.0,
            ..Default::default()
        };
        let out = post_process_prompts(&base, &closeup_opts, "", "", "", None, Some(1));
        let norms: Vec<String> = split_prompt_tags(&out[0])
            .iter()
            .map(|t| normalized_base_tag(t))
            .collect();
        assert!(norms.contains(&"close-up".to_string()));
        assert!(!norms.contains(&"black loafers".to_string()));
        assert!(!norms.contains(&"barefoot".to_string()));
        assert!(!norms.contains(&"black thighhighs".to_string()));

        // 2. When `barefoot` is in `must` (`Include`), random shot avoids close-up/upper body & keeps barefoot.
        let random_opts = ComposerPostProcessOptions {
            camera_enabled: true,
            camera_shots: DEFAULT_CAMERA_SHOTS.iter().map(|s| (*s).into()).collect(),
            camera_direction_prob: 0.0,
            ..Default::default()
        };
        let many_base = vec![base[0].clone(); 80];
        let protected_out =
            post_process_prompts(&many_base, &random_opts, "", "barefoot", "", None, Some(2));
        for p in &protected_out {
            let n: Vec<String> = split_prompt_tags(p)
                .iter()
                .map(|t| normalized_base_tag(t))
                .collect();
            assert!(n.contains(&"barefoot".to_string()));
            assert!(!n.contains(&"close-up".to_string()));
            assert!(!n.contains(&"upper body".to_string()));
        }

        // 3. Core SEX_ACTS avoid `close-up` and `portrait` in random shot mode.
        let act_base =
            vec!["1girl, 1boy, hetero, cowgirl position, vaginal, indoors".to_string(); 80];
        let act_out = post_process_prompts(&act_base, &random_opts, "", "", "", None, Some(3));
        for p in &act_out {
            let n: Vec<String> = split_prompt_tags(p)
                .iter()
                .map(|t| normalized_base_tag(t))
                .collect();
            assert!(!n.contains(&"close-up".to_string()));
            assert!(!n.contains(&"portrait".to_string()));
        }

        // 4. `from behind` drops `cleavage`/`navel` and injects `looking back` when `smile` is present.
        let behind_base =
            vec!["1girl, solo, cleavage, navel, smile, looking at viewer, dress".to_string()];
        // Ban every direction except `from behind` so `from behind` is guaranteed to be chosen.
        let ban_others = "from above, from below, straight-on, from side, profile, dutch angle, foreshortening, perspective, symmetry";
        let behind_opts = ComposerPostProcessOptions {
            camera_enabled: true,
            camera_shots: Vec::new(),
            camera_direction_prob: 1.0,
            ..Default::default()
        };
        let behind_out = post_process_prompts(
            &behind_base,
            &behind_opts,
            "",
            "",
            ban_others,
            None,
            Some(4),
        );
        let b_norms: Vec<String> = split_prompt_tags(&behind_out[0])
            .iter()
            .map(|t| normalized_base_tag(t))
            .collect();
        assert!(b_norms.contains(&"from behind".to_string()));
        assert!(!b_norms.contains(&"cleavage".to_string()));
        assert!(!b_norms.contains(&"navel".to_string()));
        assert!(b_norms.contains(&"looking back".to_string()));

        // 5. `from below` drops `looking up`.
        let low_base = vec!["1girl, solo, looking up, standing, outdoors".to_string()];
        let ban_except_below = "from above, straight-on, from side, profile, from behind, dutch angle, foreshortening, perspective, symmetry";
        let low_out = post_process_prompts(
            &low_base,
            &behind_opts,
            "",
            "",
            ban_except_below,
            None,
            Some(5),
        );
        let l_norms: Vec<String> = split_prompt_tags(&low_out[0])
            .iter()
            .map(|t| normalized_base_tag(t))
            .collect();
        assert!(l_norms.contains(&"from below".to_string()));
        assert!(!l_norms.contains(&"looking up".to_string()));
    }

    #[test]
    fn post_fx_respects_scene_context_categories_and_effective_bans() {
        let simple_bg_prompts = vec![
                "1girl, solo, simple background, white background, indoors, night, smile"
                    .to_string();
                200
            ];
        let opts = ComposerPostProcessOptions {
            post_fx_enabled: true,
            post_fx_prob: 1.0,
            post_fx_optical: true,
            post_fx_lighting: true,
            post_fx_color: false,
            camera_enabled: false,
            ..Default::default()
        };
        let wf = WildcardFilter {
            exact_match: vec!["film_grain".into(), "bloom".into()],
            exceptions: vec!["bloom".into()],
            ..Default::default()
        };

        let out = post_process_prompts(
            &simple_bg_prompts,
            &opts,
            "",
            "",
            "chromatic aberration",
            Some(&wf),
            Some(999),
        );

        let mut saw_bloom = false;
        for p in &out {
            let n: HashSet<String> = split_prompt_tags(p)
                .iter()
                .map(|t| normalized_base_tag(t))
                .collect();
            // Plain backdrop blocks DOF/bokeh.
            assert!(!n.contains("blurry background"));
            assert!(!n.contains("bokeh"));
            assert!(!n.contains("depth of field"));
            // Night / indoor without window blocks dappled sunlight / sunbeam.
            assert!(!n.contains("dappled sunlight"));
            assert!(!n.contains("sunbeam"));
            // Color/stylistic category is OFF.
            assert!(!n.contains("monochrome"));
            assert!(!n.contains("greyscale"));
            assert!(!n.contains("halftone"));
            assert!(!n.contains("glitch"));
            // Explicit ban & workshop exact ban respected; workshop exception rescued.
            assert!(!n.contains("film grain"));
            assert!(!n.contains("chromatic aberration"));
            if n.contains("bloom") {
                saw_bloom = true;
            }
        }
        assert!(
            saw_bloom,
            "workshop exception `bloom` should remain eligible"
        );
    }
}
