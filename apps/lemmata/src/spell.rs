//! Spell checking. The checking itself is lemmata-spell's; this side re-exports its single
//! source-of-truth language registry (`WR-8`, `BUG-117`).

/// Languages with a dictionary, bundled or downloaded on demand (lemmata-spell's registry).
pub use lemmata_spell::ALL_LANGUAGES as LANGUAGES;
