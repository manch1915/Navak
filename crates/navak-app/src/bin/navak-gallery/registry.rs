//! The list of gallery pages and the search over it.
//!
//! A page is a stable id, a title in every language and a render function;
//! the list itself is in `pages/mod.rs`, one name per page.

use gpui_kit::component::input::InputState;
use gpui_kit::{AnyElement, App, Entity, WeakEntity, Window};
use navak_app::i18n::{GalleryStrings, Language, Strings};
use navak_app::theme::NavakTokens;

use crate::gallery::Gallery;
pub(crate) use crate::pages::PAGES;

/// Everything a page reads while it renders.
pub(crate) struct PageContext<'a> {
    /// Gallery strings in the interface language.
    pub(crate) strings: &'static GalleryStrings,
    /// Window strings in the interface language, for components that show
    /// them (state labels, the link text).
    pub(crate) app_strings: &'static Strings,
    /// The roles on screen.
    pub(crate) tokens: &'a NavakTokens,
    /// State of the interactive samples.
    pub(crate) demo: &'a Demo,
}

/// State the interactive samples keep between frames.
pub(crate) struct Demo {
    /// The gallery view, for sample handlers that change this state.
    pub(crate) view: WeakEntity<Gallery>,
    /// The sample text field.
    pub(crate) input: Entity<InputState>,
    /// The field at the library's small height.
    pub(crate) input_small: Entity<InputState>,
    /// The field given Navak's row height.
    pub(crate) input_row: Entity<InputState>,
    /// The sample switch.
    pub(crate) switch_on: bool,
    /// The sample checkbox.
    pub(crate) checked: bool,
    /// Highlights of the sample code blocks.
    pub(crate) code: navak_app::code::CodeShared,
    /// Diffs of the sample edit cards.
    pub(crate) diffs: navak_app::diff::store::DiffShared,
    /// Thumbnails of the sample pictures.
    pub(crate) media: navak_app::media::MediaShared,
}

/// One page of the gallery.
pub(crate) struct Page {
    /// Stable id: element ids, `--page=<id>` and search.
    pub(crate) id: &'static str,
    /// The page title in the given strings.
    pub(crate) title: fn(&GalleryStrings) -> &'static str,
    /// Builds the page body.
    pub(crate) render: fn(&PageContext<'_>, &mut Window, &mut App) -> AnyElement,
}

/// The index of the page with `id`.
pub(crate) fn find(id: &str) -> Option<usize> {
    PAGES.iter().position(|page| page.id == id)
}

/// The indexes of the pages whose id or title, in any language, contains
/// `query` (case-insensitive, surrounding spaces ignored), in list order.
/// An empty query matches every page.
pub(crate) fn search(pages: &[Page], query: &str) -> Vec<usize> {
    let query = query.trim().to_lowercase();
    pages
        .iter()
        .enumerate()
        .filter(|(_, page)| {
            query.is_empty()
                || page.id.contains(&query)
                || [Language::English, Language::Russian]
                    .into_iter()
                    .any(|language| {
                        (page.title)(language.gallery_strings())
                            .to_lowercase()
                            .contains(&query)
                    })
        })
        .map(|(index, _)| index)
        .collect()
}

#[cfg(test)]
mod tests {
    use std::collections::HashSet;

    use super::*;

    const LANGUAGES: [Language; 2] = [Language::English, Language::Russian];

    #[test]
    fn registry_is_not_empty_and_ids_are_unique() {
        assert!(!PAGES.is_empty());
        let ids: HashSet<&str> = PAGES.iter().map(|page| page.id).collect();
        assert_eq!(ids.len(), PAGES.len());
        for page in PAGES {
            assert!(
                page.id.chars().all(|c| c.is_ascii_lowercase() || c == '-'),
                "{}",
                page.id
            );
        }
    }

    #[test]
    fn every_page_has_a_title_in_both_languages() {
        for language in LANGUAGES {
            let titles: HashSet<&str> = PAGES
                .iter()
                .map(|page| (page.title)(language.gallery_strings()))
                .collect();
            assert_eq!(titles.len(), PAGES.len(), "{language:?}");
            assert!(titles.iter().all(|title| !title.trim().is_empty()));
        }
        for page in PAGES {
            let [en, ru] = LANGUAGES.map(|l| (page.title)(l.gallery_strings()));
            assert_ne!(en, ru, "{} is not translated", page.id);
        }
    }

    #[test]
    fn search_finds_pages_by_a_part_of_the_title_in_either_language() {
        let states = find("states");
        assert!(states.is_some());
        for query in ["sess", "SESSION st", "сосТОЯН", "  сессии ", "states"] {
            let found = search(PAGES, query);
            assert!(
                found.iter().any(|index| Some(*index) == states),
                "{query:?} -> {found:?}"
            );
        }
        let library = find("library");
        for query in ["librar", "библиот"] {
            assert_eq!(
                search(PAGES, query),
                library.into_iter().collect::<Vec<_>>()
            );
        }
    }

    #[test]
    fn empty_query_lists_every_page_and_nonsense_lists_none() {
        assert_eq!(search(PAGES, "").len(), PAGES.len());
        assert_eq!(search(PAGES, "   ").len(), PAGES.len());
        assert!(search(PAGES, "zzzz-нет-такой").is_empty());
    }

    #[test]
    fn the_first_page_is_the_default() {
        assert_eq!(find(PAGES[0].id), Some(0));
        assert_eq!(find("nope"), None);
    }
}
