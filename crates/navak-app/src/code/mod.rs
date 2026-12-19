//! Code in the feed: blocks of answers and the code a tool read, with
//! syntax colours worked out off the interface thread.
//!
//! - [`syntax`] turns lines into runs with roles, resumable line by line;
//! - [`store`] keeps what is highlighted for the blocks near the screen and
//!   hands out one background job per block at a time;
//! - [`view`] draws a block: header, copy, lines, fold;
//! - [`markdown`] puts the blocks of answers in Navak's hands instead of the
//!   markdown state's.
//!
//! Why `syntect` and not the library's tree-sitter highlighting:
//! `docs/DECISIONS.md`, 2026-12-03.

pub mod markdown;
pub mod store;
pub mod syntax;
pub mod view;

pub use store::{CodeKey, CodeStore};
pub use view::CodeShared;
