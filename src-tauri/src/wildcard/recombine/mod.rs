//! Mechanical prompt recombination — the counterpart to [`super::bundles`].
//!
//! `bundles` samples statistically: it finds the corpus lines nearest a seed line and draws a
//! fragment per slot. That produces coherent prompts, but there is nowhere for the user to
//! stand — "change only the character", "take the colours out of the outfit" are not things
//! it can be asked, because it does not know what its fragments mean.
//!
//! This module knows. It runs a prompt through named stages, each a pure function over a tag
//! list that records what it changed:
//!
//! ```text
//! decompose → swap → conflict → decolour → recolour
//! ```
//!
//! - [`decompose`] splits the prompt into components ([`lexicon`] decides which).
//! - `swap` replaces the components the user asked to vary, keeping the rest — including a
//!   pinned character block.
//! - `conflict` removes tags that cannot coexist. Swapping a character in is what creates
//!   most of them: a character block carries every canonical appearance tag, and `covered
//!   eyes` arriving from somewhere else invalidates the `red eyes` that came with it.
//! - `decolour` strips hardcoded outfit colours so the model picks its own.
//! - `recolour` puts colours back, from a palette that is either copied from a real corpus
//!   outfit or built on the colour wheel — and never emits a tag the dictionary does not know.
//!
//! Every stage appends to a trace, so a finished prompt can explain itself.

pub mod bindings;
pub mod commands;
pub mod conflicts;
pub mod decompose;
pub mod export;
pub mod lexicon;
pub mod outfits;
pub mod benchmark;
pub mod avoid;
pub mod boilerplate;
pub mod colour;
pub mod palette;
pub mod preference;
pub mod screen;
pub mod solo;
pub mod swap;
pub mod wardrobe;
pub mod wildsample;
