//! Mechanical prompt recombination.
//!
//! Statistical bundle sampling only sees surface co-occurrence, so there is nowhere for the
//! user to stand — "change only the character", "take the colours out of the outfit" are not
//! things it can be asked, because it does not know what its fragments mean.
//!
//! This module knows. It runs a prompt through named stages, each a pure function over a tag
//! list that records what it changed:
//!
//! ```text
//! decompose → swap → conflict → decolour → recolour
//! ```
//!
//! - [`decompose`] splits the prompt into components ([`lexicon`] decides which).
//! - [`swap`] replaces the components the user asked to vary, keeping the rest — including a
//!   pinned character block.
//! - [`conflicts`] removes tags that cannot coexist. Swapping a character in is what creates
//!   most of them: a character block carries every canonical appearance tag, and `covered
//!   eyes` arriving from somewhere else invalidates the `red eyes` that came with it.
//! - [`colour`] strips hardcoded outfit colours (`decolour`) so the model picks its own,
//!   and optionally puts colours back (`recolour`) from a corpus-matched or wheel palette.
//!
//! Every stage appends to a trace, so a finished prompt can explain itself.

pub mod avoid;
pub mod benchmark;
pub mod bindings;
pub mod boilerplate;
pub mod colour;
pub mod conflicts;
pub mod cooc;
pub mod decompose;
pub mod export;
pub mod lexicon;
pub mod ops;
pub mod outfits;
pub mod palette;
pub mod preference;
pub mod screen;
pub mod solo;
pub mod swap;
pub mod wardrobe;
pub mod wildsample;

pub use cooc::CoocIndex;
