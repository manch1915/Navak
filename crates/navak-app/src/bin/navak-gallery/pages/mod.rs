//! The gallery pages, one module each.
//!
//! Adding a page: write `pages/<name>.rs` with a `pub(crate) const PAGE:
//! Page`, then add `<name>` to the list below. The list order is the order
//! in the window.

mod common;

macro_rules! pages {
    ($($name:ident),* $(,)?) => {
        $(mod $name;)*

        /// Every page, in the order of the list in the window.
        pub(crate) const PAGES: &[crate::registry::Page] = &[$($name::PAGE),*];
    };
}

pages![kit, color, text, spacing, states, sample, library, link];
