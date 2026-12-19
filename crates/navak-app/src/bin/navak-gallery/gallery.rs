//! The gallery window: switches on top, the page list with its search on the
//! left, the open page on the right.

use gpui_kit::component::button::{Button, ButtonGroup, ButtonVariants as _};
use gpui_kit::component::input::{Input, InputEvent, InputState};
use gpui_kit::component::menu::{DropdownMenu as _, PopupMenuItem};
use gpui_kit::component::switch::Switch;
use gpui_kit::component::{Selectable as _, Sizable as _, h_flex, v_flex};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::{
    App, AppContext as _, Context, Entity, FocusHandle, InteractiveElement as _, IntoElement,
    KeyBinding, ParentElement as _, Render, SharedString, StatefulInteractiveElement as _,
    Styled as _, Subscription, Window, div,
};
use navak_app::i18n::{GalleryStrings, Language, Strings};
use navak_app::theme::{
    self, AccentChoice, ActiveTokens as _, Density, NavakTokens, TextRoleStyle as _, ThemeChoice,
    UiScale, px_rems,
};
use navak_app::window::{status_bar, title_bar};

use crate::registry::{self, Demo, PAGES, PageContext};

gpui_kit::actions!(
    gallery,
    [
        /// Moves the highlight in the page list up.
        SelectPrev,
        /// Moves the highlight in the page list down.
        SelectNext,
        /// Opens the highlighted page.
        OpenSelected,
        /// Puts the focus into the page search.
        FocusSearch,
        /// System, dark, light, high contrast, system…
        CycleTheme,
        /// Navak's accent, the system's, Navak's…
        CycleAccent,
        /// Compact, standard, comfortable, compact…
        CycleDensity,
        /// The next larger zoom step.
        ZoomIn,
        /// The next smaller zoom step.
        ZoomOut,
        /// Back to 100 %.
        ZoomReset,
        /// Grayscale on or off.
        ToggleGrayscale,
        /// A sample menu item; does nothing.
        MenuPick,
    ]
);

/// The whole window: shortcuts for the switches work everywhere in it.
const CONTEXT: &str = "Gallery";
/// The search and the page list: arrows and Enter.
const NAV_CONTEXT: &str = "GalleryNav";
/// The page list itself, where `/` is not text.
const LIST_CONTEXT: &str = "GalleryList";
/// The open page, where `/` is not text either.
const PAGE_CONTEXT: &str = "GalleryPage";

const THEMES: [ThemeChoice; 4] = [
    ThemeChoice::System,
    ThemeChoice::Dark,
    ThemeChoice::Light,
    ThemeChoice::HighContrast,
];

const ACCENTS: [AccentChoice; 2] = [AccentChoice::Navak, AccentChoice::System];

/// Registers the gallery's shortcuts. Call once after `gpui_kit::init`.
pub(crate) fn bind_keys(cx: &mut App) {
    cx.bind_keys([
        KeyBinding::new("ctrl-f", FocusSearch, Some(CONTEXT)),
        KeyBinding::new("/", FocusSearch, Some(LIST_CONTEXT)),
        KeyBinding::new("/", FocusSearch, Some(PAGE_CONTEXT)),
        KeyBinding::new("up", SelectPrev, Some(NAV_CONTEXT)),
        KeyBinding::new("down", SelectNext, Some(NAV_CONTEXT)),
        KeyBinding::new("enter", OpenSelected, Some(NAV_CONTEXT)),
        KeyBinding::new("alt-t", CycleTheme, Some(CONTEXT)),
        KeyBinding::new("alt-d", CycleDensity, Some(CONTEXT)),
        KeyBinding::new("alt-a", CycleAccent, Some(CONTEXT)),
        KeyBinding::new("ctrl-=", ZoomIn, Some(CONTEXT)),
        KeyBinding::new("ctrl--", ZoomOut, Some(CONTEXT)),
        KeyBinding::new("ctrl-0", ZoomReset, Some(CONTEXT)),
        KeyBinding::new("alt-g", ToggleGrayscale, Some(CONTEXT)),
    ]);
}

/// Below this window width, in rems, the toolbar switches become dropdowns.
const SEGMENTS_MIN_REMS: f32 = 78.;

/// How a toolbar switch is drawn.
#[derive(Clone, Copy)]
struct SwitchStyle {
    /// A dropdown showing the current value instead of segments.
    narrow: bool,
    /// The contrast theme is on: its button colours cannot tell a selected
    /// segment by fill, so the selected one takes the highlight.
    contrast: bool,
}

/// One toolbar switch: a caption and its options, as segments or, when
/// narrow, as a dropdown whose button names the current option.
fn switch<T: Copy + PartialEq + 'static>(
    id: &'static str,
    label: &'static str,
    options: Vec<(T, SharedString)>,
    current: T,
    apply: fn(T, &mut App),
    style: SwitchStyle,
    tokens: &NavakTokens,
) -> impl IntoElement + use<T> {
    let control = if style.narrow {
        let name = options
            .iter()
            .find(|(item, _)| *item == current)
            .map(|(_, name)| name.clone())
            .unwrap_or_default();
        Button::new(SharedString::from(format!("{id}-menu")))
            .label(name)
            .dropdown_caret(true)
            .with_size(tokens.control)
            .dropdown_menu(move |menu, _, _| {
                options.iter().fold(menu, |menu, (item, name)| {
                    let item = *item;
                    menu.item(
                        PopupMenuItem::new(name.clone())
                            .checked(item == current)
                            .on_click(move |_, _, cx| apply(item, cx)),
                    )
                })
            })
            .into_any_element()
    } else {
        let values: Vec<T> = options.iter().map(|(item, _)| *item).collect();
        ButtonGroup::new(id)
            .with_size(tokens.control)
            .children(
                options
                    .into_iter()
                    .enumerate()
                    .map(|(index, (item, name))| {
                        let selected = item == current;
                        let button = Button::new(SharedString::from(format!("{id}-{index}")))
                            .label(name)
                            .selected(selected);
                        if selected && style.contrast {
                            button.primary()
                        } else {
                            button
                        }
                    }),
            )
            .on_click(move |selected: &Vec<usize>, _, cx| {
                if let Some(item) = selected.first().and_then(|index| values.get(*index)) {
                    apply(*item, cx);
                }
            })
            .into_any_element()
    };
    h_flex()
        .flex_shrink_0()
        .gap(tokens.space.sm)
        .items_center()
        .child(
            div()
                .text_role(tokens.font.caption)
                .text_color(tokens.text.secondary)
                .child(label),
        )
        .child(control)
}

/// The next item of `items` after `current`, wrapping around.
fn next_of<T: PartialEq + Copy>(items: &[T], current: T) -> Option<T> {
    let position = items.iter().position(|item| *item == current)?;
    items.get((position + 1) % items.len()).copied()
}

/// Root view of the gallery window.
pub(crate) struct Gallery {
    strings: &'static GalleryStrings,
    app_strings: &'static Strings,
    search: Entity<InputState>,
    list_focus: FocusHandle,
    page_focus: FocusHandle,
    /// Indexes into [`PAGES`] that match the search, in list order.
    matches: Vec<usize>,
    /// The highlighted row: an index into `matches`.
    cursor: usize,
    /// The open page: an index into [`PAGES`].
    current: usize,
    /// State of the interactive samples on the pages.
    pub(crate) demo: Demo,
    _subscriptions: Vec<Subscription>,
}

impl Gallery {
    pub(crate) fn new(
        language: Language,
        start_page: usize,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let strings = language.gallery_strings();
        let search = cx.new(|cx| {
            InputState::new(window, cx)
                .placeholder(strings.search_placeholder)
                .clean_on_escape()
        });
        let mut field = |cx: &mut Context<Self>| {
            cx.new(|cx| InputState::new(window, cx).placeholder(strings.lib_input_placeholder))
        };
        let demo = Demo {
            view: cx.weak_entity(),
            input: field(cx),
            input_small: field(cx),
            input_row: field(cx),
            switch_on: true,
            checked: false,
            code: navak_app::code::CodeShared::new(cx.entity_id()),
            diffs: navak_app::diff::store::DiffShared::new(cx.entity_id()),
            media: navak_app::media::MediaShared::new(cx.entity_id()),
        };
        let subscriptions = vec![
            cx.subscribe_in(&search, window, Self::on_search_event),
            // Light/dark switches arrive from GPUI; a contrast theme or a new
            // accent is re-read when the window comes back to the front
            // (see `theme::refresh_system`).
            cx.observe_window_appearance(window, |_, window, cx| {
                theme::follow_system(window.appearance(), cx);
            }),
            cx.observe_window_activation(window, |_, window, cx| {
                if window.is_window_active() {
                    theme::refresh_system(cx);
                }
            }),
        ];
        // Typing finds a page right away; arrows and Enter work from here.
        search.update(cx, |search, cx| search.focus(window, cx));
        Self {
            strings,
            app_strings: language.strings(),
            search,
            list_focus: cx.focus_handle(),
            page_focus: cx.focus_handle(),
            matches: (0..PAGES.len()).collect(),
            cursor: start_page,
            current: start_page,
            demo,
            _subscriptions: subscriptions,
        }
    }

    fn on_search_event(
        &mut self,
        search: &Entity<InputState>,
        event: &InputEvent,
        _window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        match event {
            InputEvent::Change => {
                let query = search.read(cx).value();
                self.matches = registry::search(PAGES, &query);
                // Keep the open page highlighted while it still matches.
                self.cursor = self
                    .matches
                    .iter()
                    .position(|index| *index == self.current)
                    .unwrap_or(0);
                cx.notify();
            }
            InputEvent::PressEnter { .. } => self.open_highlighted(cx),
            InputEvent::Focus | InputEvent::Blur => {}
        }
    }

    fn open_highlighted(&mut self, cx: &mut Context<Self>) {
        if let Some(&index) = self.matches.get(self.cursor)
            && self.current != index
        {
            self.current = index;
            cx.notify();
        }
    }

    fn select_prev(&mut self, _: &SelectPrev, _: &mut Window, cx: &mut Context<Self>) {
        if self.cursor > 0 {
            self.cursor -= 1;
            cx.notify();
        }
    }

    fn select_next(&mut self, _: &SelectNext, _: &mut Window, cx: &mut Context<Self>) {
        if self.cursor + 1 < self.matches.len() {
            self.cursor += 1;
            cx.notify();
        }
    }

    fn open_selected(&mut self, _: &OpenSelected, _: &mut Window, cx: &mut Context<Self>) {
        self.open_highlighted(cx);
    }

    fn focus_search(&mut self, _: &FocusSearch, window: &mut Window, cx: &mut Context<Self>) {
        self.search
            .update(cx, |search, cx| search.focus(window, cx));
    }

    fn cycle_theme(&mut self, _: &CycleTheme, _: &mut Window, cx: &mut Context<Self>) {
        if let Some(next) = next_of(&THEMES, cx.appearance().choice()) {
            theme::choose(next, cx);
        }
    }

    fn cycle_accent(&mut self, _: &CycleAccent, _: &mut Window, cx: &mut Context<Self>) {
        if let Some(next) = next_of(&ACCENTS, cx.appearance().accent()) {
            theme::set_accent(next, cx);
        }
    }

    fn cycle_density(&mut self, _: &CycleDensity, _: &mut Window, cx: &mut Context<Self>) {
        if let Some(next) = next_of(&Density::ALL, cx.appearance().density()) {
            theme::set_density(next, cx);
        }
    }

    fn zoom_in(&mut self, _: &ZoomIn, _: &mut Window, cx: &mut Context<Self>) {
        theme::set_scale(cx.appearance().scale().larger(), cx);
    }

    fn zoom_out(&mut self, _: &ZoomOut, _: &mut Window, cx: &mut Context<Self>) {
        theme::set_scale(cx.appearance().scale().smaller(), cx);
    }

    fn zoom_reset(&mut self, _: &ZoomReset, _: &mut Window, cx: &mut Context<Self>) {
        theme::set_scale(UiScale::DEFAULT, cx);
    }

    fn toggle_grayscale(&mut self, _: &ToggleGrayscale, _: &mut Window, cx: &mut Context<Self>) {
        let grayscale = !cx.appearance().grayscale();
        theme::set_grayscale(grayscale, cx);
    }

    fn toolbar(&self, tokens: &NavakTokens, window: &Window, cx: &App) -> impl IntoElement + use<> {
        let strings = self.strings;
        let appearance = cx.appearance();
        // In rems, so the switch happens at the same layout whatever the
        // zoom: at 150 % a 1280 px window is about 53 rem wide.
        let narrow = window.viewport_size().width / window.rem_size() < SEGMENTS_MIN_REMS;
        let style = SwitchStyle {
            narrow,
            contrast: appearance.is_high_contrast(),
        };
        let themes = THEMES
            .into_iter()
            .zip(strings.theme_names)
            .map(|(item, name)| (item, SharedString::from(name)))
            .collect();
        let densities = Density::ALL
            .into_iter()
            .zip(strings.density_names)
            .map(|(item, name)| (item, SharedString::from(name)))
            .collect();
        let accents = ACCENTS
            .into_iter()
            .zip(strings.accent_names)
            .map(|(item, name)| (item, SharedString::from(name)))
            .collect();
        let scales = UiScale::STEPS
            .into_iter()
            .map(|step| (step, SharedString::from(format!("{} %", step.percent()))))
            .collect();
        h_flex()
            .id("toolbar")
            // The last resort when even the dropdowns do not fit: the bar
            // scrolls sideways instead of wrapping or clipping a switch.
            .overflow_x_scroll()
            .flex_shrink_0()
            .items_center()
            .gap(tokens.space.xxl)
            .px(tokens.space.lg)
            .py(tokens.space.sm)
            .bg(tokens.surface.app)
            .border_b_1()
            .border_color(tokens.border.hairline)
            .child(switch(
                "theme",
                strings.theme_label,
                themes,
                appearance.choice(),
                theme::choose,
                style,
                tokens,
            ))
            .child(switch(
                "density",
                strings.density_label,
                densities,
                appearance.density(),
                theme::set_density,
                style,
                tokens,
            ))
            // Six steps never fit as segments next to the rest; the zoom
            // also has its shortcuts.
            .child(switch(
                "scale",
                strings.scale_label,
                scales,
                appearance.scale(),
                theme::set_scale,
                SwitchStyle {
                    narrow: true,
                    ..style
                },
                tokens,
            ))
            .child(switch(
                "accent",
                strings.accent_label,
                accents,
                appearance.accent(),
                theme::set_accent,
                style,
                tokens,
            ))
            .child(
                div().flex_shrink_0().child(
                    Switch::new("grayscale")
                        .label(strings.grayscale_label)
                        .checked(appearance.grayscale())
                        .with_size(tokens.control)
                        .on_click(|checked: &bool, _, cx| theme::set_grayscale(*checked, cx)),
                ),
            )
    }

    fn page_list(&self, tokens: &NavakTokens, cx: &mut Context<Self>) -> impl IntoElement + use<> {
        let rows = self
            .matches
            .iter()
            .enumerate()
            .filter_map(|(position, &index)| {
                let page = PAGES.get(index)?;
                let open = index == self.current;
                let highlighted = position == self.cursor;
                Some(
                    h_flex()
                        .id(page.id)
                        .flex_shrink_0()
                        .h(tokens.size.row)
                        .px(tokens.space.md)
                        .items_center()
                        .rounded(tokens.radius.md)
                        .border_1()
                        .border_color(tokens.surface.panel)
                        .text_role(if open {
                            tokens.font.strong
                        } else {
                            tokens.font.body
                        })
                        .text_color(if open {
                            tokens.text.primary
                        } else {
                            tokens.text.secondary
                        })
                        .when(open, |row| row.bg(tokens.surface.hover))
                        .when(!open, |row| row.hover(|row| row.bg(tokens.surface.hover)))
                        // The keyboard highlight differs from the open page
                        // until Enter: a ring, so both stay visible.
                        .when(highlighted && !open, |row| {
                            row.border_color(tokens.border.focus)
                        })
                        .child((page.title)(self.strings))
                        .on_click(cx.listener(move |this, _, window, cx| {
                            this.cursor = position;
                            this.current = index;
                            this.list_focus.focus(window, cx);
                            cx.notify();
                        })),
                )
            });
        v_flex()
            .w(px_rems(232))
            .flex_shrink_0()
            .bg(tokens.surface.panel)
            .border_r_1()
            .border_color(tokens.border.hairline)
            .key_context(NAV_CONTEXT)
            .on_action(cx.listener(Self::select_prev))
            .on_action(cx.listener(Self::select_next))
            .on_action(cx.listener(Self::open_selected))
            .child(
                div().p(tokens.space.md).child(
                    Input::new(&self.search)
                        .with_size(tokens.control)
                        .cleanable(true),
                ),
            )
            .child(
                v_flex()
                    .id("page-list")
                    .key_context(LIST_CONTEXT)
                    .track_focus(&self.list_focus)
                    .flex_1()
                    .min_h_0()
                    .overflow_y_scroll()
                    .px(tokens.space.sm)
                    .gap(tokens.space.xxs)
                    .children(rows)
                    .when(self.matches.is_empty(), |list| {
                        list.child(
                            div()
                                .px(tokens.space.md)
                                .text_role(tokens.font.body)
                                .text_color(tokens.text.secondary)
                                .child(self.strings.no_matches),
                        )
                    }),
            )
    }
}

impl Render for Gallery {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let tokens = *cx.tokens();
        let toolbar = self.toolbar(&tokens, window, cx);
        let list = self.page_list(&tokens, cx);
        let page = PAGES.get(self.current).or(PAGES.first());
        let body = page.map(|page| {
            let context = PageContext {
                strings: self.strings,
                app_strings: self.app_strings,
                tokens: &tokens,
                demo: &self.demo,
            };
            (page.render)(&context, window, cx)
        });
        let title = page
            .map(|page| (page.title)(self.strings))
            .unwrap_or_default();
        let scroll_id = SharedString::from(format!(
            "page-{}",
            page.map(|page| page.id).unwrap_or_default()
        ));

        v_flex()
            .size_full()
            .key_context(CONTEXT)
            .on_action(cx.listener(Self::focus_search))
            .on_action(cx.listener(Self::cycle_theme))
            .on_action(cx.listener(Self::cycle_density))
            .on_action(cx.listener(Self::cycle_accent))
            .on_action(cx.listener(Self::zoom_in))
            .on_action(cx.listener(Self::zoom_out))
            .on_action(cx.listener(Self::zoom_reset))
            .on_action(cx.listener(Self::toggle_grayscale))
            .bg(tokens.surface.canvas)
            .text_color(tokens.text.primary)
            .child(title_bar(&tokens, self.strings.window_title))
            .child(toolbar)
            .child(
                h_flex()
                    .flex_1()
                    .min_h_0()
                    .items_stretch()
                    .child(list)
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .key_context(PAGE_CONTEXT)
                            .track_focus(&self.page_focus)
                            .child(
                                // Its own id per page, so every page opens
                                // scrolled to the top.
                                v_flex()
                                    .id(scroll_id)
                                    .size_full()
                                    .overflow_y_scroll()
                                    .p(tokens.space.xl)
                                    .gap(tokens.space.xl)
                                    .child(div().text_role(tokens.font.title).child(title))
                                    .children(body),
                            ),
                    ),
            )
            .child(status_bar(&tokens).left(self.strings.hints))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cycling_wraps_around() {
        assert_eq!(
            next_of(&THEMES, ThemeChoice::Light),
            Some(ThemeChoice::HighContrast)
        );
        assert_eq!(
            next_of(&THEMES, ThemeChoice::HighContrast),
            Some(ThemeChoice::System)
        );
        assert_eq!(
            next_of(&ACCENTS, AccentChoice::System),
            Some(AccentChoice::Navak)
        );
        assert_eq!(
            next_of(&Density::ALL, Density::Compact),
            Some(Density::Standard)
        );
    }
}
