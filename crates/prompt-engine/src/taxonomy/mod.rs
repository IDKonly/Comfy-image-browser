//! Tag Taxonomy (formerly `Classifier`): prompt subset waterfall, word groups, and scene registers.

pub mod prompts;
pub mod registers;

pub use prompts::{
    classify_prompts, ClassificationResult, ClassifierSubset, SubsetMatch, TaxonomyPreset,
    TaxonomyResult, TaxonomySubset, TaxonomyWordGroup, WordGroup,
};
pub use registers::{
    classify_registers, RegisterClassificationResult, RegisterDef, TaxonomyRegister,
};
