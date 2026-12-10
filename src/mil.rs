//! MIL (MusicLang Intermediate Language): domain types and text syntax.
//!
//! Types and stack defaults are defined in Step 2 of `plan.md`, the nom parser
//! in [`parser`] (Step 3), and the text printer in [`emit`].

pub mod emit;
pub mod parser;