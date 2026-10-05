use serde::{Serialize, Deserialize};

#[derive(Serialize, Deserialize, Debug, Clone, Default)]
pub struct WildcardFilter {
    pub partial_match: Vec<String>,
    pub exact_match: Vec<String>,
    pub exceptions: Vec<String>,
    pub max_words: u32,
    pub min_tags: u32,
    pub max_depth: u32,
    pub simple_mode: bool,
    pub simple_exclusions: Vec<String>,
    pub mix_mode: bool,
    pub mix_depth: u32, // New: depth at which to start mixing features
    pub mix_tandem_min_branches: u32, // Minimum branches to consider tandem
    pub mix_tandem_ratio: f32, // Probability threshold for tandem
    pub preserve_order: bool,
    /// Read each image's *enhancer output* instead of the prompt the user typed.
    /// Images whose metadata records no enhancer output are skipped, so the mode
    /// yields exactly the set of prompts that went through one.
    #[serde(default)]
    pub use_enhanced: bool,

    // --- Dictionary rules (see `tagdict.rs`) ---------------------------------
    //
    // These describe tags by *kind* rather than by spelling, so they keep working on
    // characters and franchises the exclusion lists have never seen. All of them are
    // inert unless a dictionary is installed, and `exceptions` still overrides them,
    // so a filter saved before this existed behaves exactly as it did.
    /// Categories to drop, by `TagCategory::rule_id` — `character`, `copyright`,
    /// `artist`, `meta`, `quality`, `syntax`, `unknown`.
    #[serde(default)]
    pub drop_categories: Vec<String>,
    /// Identity-attribute groups to drop, by `identity::GROUPS` id — `hair`, `eyes`,
    /// `kemonomimi`, `body`, `skin`, `count`. Danbooru files these as ordinary general
    /// tags, but they pin a line to one character.
    #[serde(default)]
    pub identity_groups: Vec<String>,
    /// Facets (`facets::all()` ids) whose members are folded onto one slot instead of
    /// being dropped, then expanded back to `{a|b|c}` over the values the run actually
    /// saw. Abstraction wins over the drop rules: naming a facet here means you want
    /// that attribute varied, not removed.
    #[serde(default)]
    pub abstract_facets: Vec<String>,
    /// Drop dictionary tags with fewer danbooru posts than this. 0 disables the rule.
    /// Only tags with a CSV row are judged — a tag the dictionary has never heard of
    /// has no count to be rare by, and is the `unknown` rule's business.
    #[serde(default)]
    pub min_post_count: u32,
}
