//! The settings screen (`Ctrl+,`): the sections on the left, the chosen
//! section's options on the right, over the window.
//!
//! Sections are registered in one place ([`registry::sections`]); each is a
//! type implementing [`section::Section`]. The screen owns the frame, the
//! section list and the keyboard ([`model::Cursor`]): `↑↓` choose, `→`,
//! `Tab` or `Enter` go into the options, `←` or `Shift+Tab` come back,
//! `Enter` or `Space` apply the option under the cursor, `Ctrl+Tab` steps
//! the sections round, `Esc` closes and gives focus back to where it was.
//!
//! `NAVAK_TEST_SETTINGS=<section id>` opens the screen at that section on
//! the first frame and prints `SETTINGS open section=<id>`, for pictures;
//! only in a window run off screen (`NAVAK_TEST_OFFSCREEN=1`).

pub mod appearance;
pub mod devices;
pub mod keys;
pub mod model;
pub(crate) mod plugins;
pub mod providers;
pub mod registry;
pub mod section;
pub mod startup;
pub mod strings;
pub mod telegram;
pub mod updates;

#[cfg(test)]
mod ui_tests;

use gpui_kit::component::{h_flex, v_flex};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::{
    AnyElement, App, Context, Div, FocusHandle, InteractiveElement as _, IntoElement, KeyBinding,
    MouseButton, ParentElement as _, Render, ScrollHandle, StatefulInteractiveElement as _,
    Styled as _, Window, div, px,
};

use crate::i18n::Strings;
use crate::sidebar::WINDOW_CONTEXT;
use crate::theme::{ActiveTokens as _, NavakTokens, TextRoleStyle as _, px_rems};
use model::{Cursor, Pane};
use section::{Section, SectionCx};

gpui_kit::actions!(
    settings,
    [
        /// Opens the settings, or closes them.
        ShowSettings,
        /// Closes the settings.
        CloseSettings,
        /// The previous section, or the previous option.
        SettingsUp,
        /// The next section, or the next option.
        SettingsDown,
        /// From the section list into the options.
        SettingsInto,
        /// From the options back to the section list.
        SettingsBack,
        /// Applies the option under the cursor (on the list: into the options).
        SettingsApply,
        /// The next section, round.
        SettingsNextSection,
        /// The previous section, round.
        SettingsPreviousSection,
        /// Opens the settings at the providers: their state, checks, sign-in and the
        /// added agents.
        ShowProviders,
    ]
);

/// The key context of the settings screen.
pub const SETTINGS_CONTEXT: &str = "Settings";
/// The keys that open the settings.
pub const SHOW_SETTINGS_KEYS: &str = "ctrl-,";
/// The environment variable that opens the settings at start (checks).
pub const TEST_SECTION_ENV: &str = "NAVAK_TEST_SETTINGS";

/// The widest the screen gets.
const WIDTH_PX: f32 = 880.;
/// The tallest the screen gets.
const HEIGHT_PX: f32 = 600.;
/// The room kept round it in a small window.
const MARGIN_PX: f32 = 40.;
/// The window's top bar, kept clear above the screen.
const TOP_BAR_PX: f32 = 44.;
/// The message field with the line under it, kept clear below the screen.
const FIELD_PX: f32 = 150.;
/// The room kept between the screen and the top bar or the field.
const BAND_MARGIN_PX: f32 = 16.;
/// The width of the section list.
const LIST_PX: u16 = 208;
/// The widest the options column gets.
const OPTIONS_MAX_PX: u16 = 600;

/// The keys of the screen.
pub fn bindings() -> Vec<KeyBinding> {
    let here = Some(SETTINGS_CONTEXT);
    let mut bindings = vec![
        KeyBinding::new(SHOW_SETTINGS_KEYS, ShowSettings, Some(WINDOW_CONTEXT)),
        KeyBinding::new("escape", CloseSettings, here),
        KeyBinding::new("up", SettingsUp, here),
        KeyBinding::new("down", SettingsDown, here),
        KeyBinding::new("right", SettingsInto, here),
        KeyBinding::new("tab", SettingsInto, here),
        KeyBinding::new("left", SettingsBack, here),
        KeyBinding::new("shift-tab", SettingsBack, here),
        KeyBinding::new("enter", SettingsApply, here),
        KeyBinding::new("space", SettingsApply, here),
        KeyBinding::new("ctrl-tab", SettingsNextSection, here),
        KeyBinding::new("ctrl-pagedown", SettingsNextSection, here),
        KeyBinding::new("ctrl-shift-tab", SettingsPreviousSection, here),
        KeyBinding::new("ctrl-pageup", SettingsPreviousSection, here),
    ];
    bindings.extend(telegram::bindings());
    bindings
}

/// Binds the screen's keys.
pub fn bind_keys(cx: &mut App) {
    cx.bind_keys(bindings());
    telegram::bind_editing_keys(cx);
}

/// The settings screen. See the module documentation.
pub struct SettingsView {
    pub(crate) voice_model: crate::voice_models::SelectedModel,
    strings: &'static Strings,
    sections: Vec<Box<dyn Section>>,
    cursor: Cursor,
    open: bool,
    focus: FocusHandle,
    /// Where focus was before the screen opened.
    restore: Option<FocusHandle>,
    scroll: ScrollHandle,
    reveal_option: bool,
    /// The section `NAVAK_TEST_SETTINGS` names, opened on the first frame.
    pending: Option<String>,
    _update: gpui_kit::Subscription,
}

impl SettingsView {
    /// A closed screen with the registered sections.
    pub fn new(deps: registry::Deps, cx: &mut Context<Self>) -> Self {
        Self::with_models(deps, crate::voice_models::VoiceModels::default(), cx)
    }

    fn with_models(
        deps: registry::Deps,
        models: crate::voice_models::VoiceModels,
        cx: &mut Context<Self>,
    ) -> Self {
        let strings = deps.strings;
        // The updates section shows a status that changes while open.
        let update = cx.observe(&deps.update, |this, _, cx| {
            if this.open {
                cx.notify();
            }
        });
        Self {
            strings,
            voice_model: models.selection(cx),
            sections: registry::sections_with_models(deps, models),
            cursor: Cursor::default(),
            open: false,
            focus: cx.focus_handle(),
            restore: None,
            scroll: ScrollHandle::new(),
            reveal_option: false,
            pending: test_section(
                std::env::var("NAVAK_TEST_OFFSCREEN").ok().as_deref(),
                std::env::var(TEST_SECTION_ENV).ok(),
            ),
            _update: update,
        }
    }

    /// Whether the screen is open.
    pub fn is_open(&self) -> bool {
        self.open
    }

    /// Where the keyboard stands.
    pub fn cursor(&self) -> Cursor {
        self.cursor
    }

    /// Whether the screen has focus.
    pub fn has_focus(&self, window: &Window, cx: &App) -> bool {
        self.focus.contains_focused(window, cx)
    }

    /// The sections' names, in the order of the list.
    pub fn section_ids(&self) -> Vec<&'static str> {
        self.sections.iter().map(|section| section.id()).collect()
    }

    /// Opens the screen at the section named `section` (the one chosen last
    /// for `None`), focus on the section list.
    pub fn open(&mut self, section: Option<&str>, window: &mut Window, cx: &mut Context<Self>) {
        let at = match section {
            Some(id) => model::section_index(&self.section_ids(), id),
            None => self.cursor.section(),
        };
        if !self.open {
            self.restore = window.focused(cx);
        } else if at != self.cursor.section() {
            self.section_hidden(self.cursor.section(), window, cx);
        }
        self.open = true;
        self.cursor.open_at(at, self.sections.len());
        self.focus.focus(window, cx);
        self.section_shown(window, cx);
        cx.notify();
    }

    /// Closes the screen; focus goes back to where it was.
    pub fn close(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if !self.open {
            return;
        }
        self.section_hidden(self.cursor.section(), window, cx);
        self.open = false;
        if let Some(restore) = self.restore.take() {
            restore.focus(window, cx);
        }
        cx.notify();
    }

    /// `Ctrl+,`: opens or closes.
    pub fn toggle(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.open {
            self.close(window, cx);
        } else {
            self.open(None, window, cx);
        }
    }

    fn options(&self, cx: &App) -> usize {
        self.sections
            .get(self.cursor.section())
            .map_or(0, |section| section.options(cx))
    }

    fn section_shown(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.scroll.set_offset(gpui_kit::point(px(0.), px(0.)));
        let at = self.cursor.section();
        if let Some(section) = self.sections.get_mut(at) {
            section.shown(window, cx);
        }
    }

    fn section_hidden(&mut self, at: usize, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(section) = self.sections.get_mut(at) {
            section.hidden(window, cx);
        }
    }

    fn moved(&mut self, before: usize, window: &mut Window, cx: &mut Context<Self>) {
        self.reveal_option = true;
        if self.cursor.section() != before {
            self.section_hidden(before, window, cx);
            self.section_shown(window, cx);
        }
        if self.cursor.pane() == Pane::Options {
            let option = self.cursor.option();
            if let Some(section) = self.sections.get_mut(self.cursor.section()) {
                section.cursor_moved(option);
            }
        }
        cx.notify();
    }

    fn step(&mut self, down: bool, window: &mut Window, cx: &mut Context<Self>) {
        let before = self.cursor.section();
        let options = self.options(cx);
        self.cursor.step(down, self.sections.len(), options);
        self.moved(before, window, cx);
    }

    fn cycle(&mut self, forward: bool, window: &mut Window, cx: &mut Context<Self>) {
        let before = self.cursor.section();
        self.cursor.cycle(forward, self.sections.len());
        let options = self.options(cx);
        self.cursor.fit(self.sections.len(), options);
        self.moved(before, window, cx);
    }

    fn apply(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        match self.cursor.pane() {
            Pane::Sections => {
                let options = self.options(cx);
                self.cursor.enter(options);
                self.moved(self.cursor.section(), window, cx);
            }
            Pane::Options => {
                let option = self.cursor.option();
                self.activate_option(option, window, cx);
            }
        }
    }

    /// Runs option `option` of the chosen section (a click or `Enter`).
    pub fn activate_option(&mut self, option: usize, window: &mut Window, cx: &mut Context<Self>) {
        self.reveal_option = true;
        let options = self.options(cx);
        self.cursor.point(option, options);
        let at = self.cursor.section();
        if let Some(section) = self.sections.get_mut(at) {
            section.activate(option, window, cx);
        }
        // An option may come or go with what it did (an update applied).
        let options = self.options(cx);
        self.cursor.fit(self.sections.len(), options);
        cx.notify();
    }

    /// A click on section `section` in the list.
    fn choose_section(&mut self, section: usize, window: &mut Window, cx: &mut Context<Self>) {
        let before = self.cursor.section();
        self.cursor.choose(section, self.sections.len());
        self.focus.focus(window, cx);
        self.moved(before, window, cx);
    }

    fn take_pending(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(id) = self.pending.take() else {
            return;
        };
        cx.defer_in(window, move |this, window, cx| {
            this.open(Some(&id), window, cx);
            let shown = this
                .sections
                .get(this.cursor.section())
                .map_or("", |section| section.id());
            println!("SETTINGS open section={shown}");
        });
    }

    fn list(&self, t: &NavakTokens, cx: &mut Context<Self>) -> gpui_kit::Stateful<Div> {
        let s = &self.strings.settings;
        let chosen = self.cursor.section();
        let keys_here = self.cursor.pane() == Pane::Sections;
        v_flex()
            .id("settings-sections")
            .role(gpui_kit::Role::TabList)
            .aria_label(s.title)
            .flex_none()
            .w(px_rems(LIST_PX))
            .h_full()
            .px(px_rems(8))
            .py(px_rems(10))
            .gap(px_rems(2))
            .bg(t.surface.panel)
            .border_r_1()
            .border_color(t.border.hairline)
            .child(
                div()
                    .px(px_rems(10))
                    .pt(px_rems(4))
                    .pb(px_rems(12))
                    .text_role(t.font.subtitle)
                    .text_color(t.text.primary)
                    .child(s.title),
            )
            .children(self.sections.iter().enumerate().map(|(index, section)| {
                let on = index == chosen;
                h_flex()
                    .id(("settings-section", index))
                    .role(gpui_kit::Role::Tab)
                    .aria_label(section.title(s))
                    .aria_selected(on)
                    .when(on && keys_here, |row| row.aria_active_descendant())
                    .h(px_rems(32))
                    .px(px_rems(10))
                    .gap(px_rems(10))
                    .items_center()
                    .rounded(t.radius.row)
                    .border_1()
                    .cursor_pointer()
                    .text_role(t.font.body)
                    .when(on, |row| {
                        row.bg(t.surface.selected).text_color(t.text.primary)
                    })
                    .when(!on, |row| {
                        row.text_color(t.text.secondary)
                            .hover(|row| row.bg(t.surface.hover))
                    })
                    .border_color(if on && keys_here {
                        t.border.focus
                    } else {
                        gpui_kit::transparent_black()
                    })
                    .child(section.icon().size(px_rems(15)).text_color(if on {
                        t.text.primary
                    } else {
                        t.text.tertiary
                    }))
                    .child(div().flex_1().min_w_0().truncate().child(section.title(s)))
                    .on_click(cx.listener(move |this, _, window, cx| {
                        this.choose_section(index, window, cx);
                    }))
            }))
    }

    fn body(&mut self, t: &NavakTokens, window: &mut Window, cx: &mut Context<Self>) -> Div {
        let s = &self.strings.settings;
        let at = self.cursor.section();
        let scx = SectionCx {
            strings: self.strings,
            tokens: t,
            cursor: self.cursor.focused_option(),
            reveal: std::mem::take(&mut self.reveal_option).then(|| self.scroll.clone()),
        };
        let Some(section) = self.sections.get_mut(at) else {
            return v_flex().flex_1();
        };
        let (title, hint) = (section.title(s), section.hint(s));
        let (shortcuts, omitted): (&str, &[&str]) = match self.cursor.pane() {
            Pane::Sections if section.options(cx) == 0 => (s.section_keys, &["→"]),
            Pane::Sections => (s.section_keys, &[]),
            Pane::Options if section.id() == "keys" => (s.footer, &["Enter"]),
            Pane::Options => (s.footer, &[]),
        };
        let scrolls_itself = section.scrolls_itself();
        let content = section.render(&scx, window, cx);
        let heading = h_flex()
            .flex_none()
            .w_full()
            .items_start()
            .gap(px_rems(16))
            .px(px_rems(28))
            .pt(px_rems(22))
            .pb(px_rems(16))
            .child(
                v_flex()
                    .flex_1()
                    .min_w_0()
                    .gap(px_rems(4))
                    .child(
                        div()
                            .text_role(t.font.title)
                            .text_color(t.text.primary)
                            .child(title),
                    )
                    .when(!hint.is_empty(), |heading| {
                        heading.child(
                            div()
                                .text_role(t.font.caption)
                                .text_color(t.text.tertiary)
                                .child(hint),
                        )
                    }),
            )
            .child(
                h_flex()
                    .id("settings-close")
                    .role(gpui_kit::Role::Button)
                    .aria_label(s.close)
                    .flex_none()
                    .h(px_rems(28))
                    .pl(px_rems(8))
                    .pr(px_rems(6))
                    .gap(px_rems(6))
                    .items_center()
                    .rounded(t.radius.icon)
                    .cursor_pointer()
                    .hover(|b| b.bg(t.surface.hover))
                    .tooltip({
                        let tip = s.close;
                        move |window, cx| {
                            gpui_kit::component::tooltip::Tooltip::new(tip).build(window, cx)
                        }
                    })
                    .child(crate::ui::key(t, "Esc"))
                    .child(crate::ui::icon(
                        gpui_kit::component::IconName::Close,
                        14,
                        t.text.tertiary,
                    ))
                    .on_click(cx.listener(|this, _, window, cx| this.close(window, cx))),
            );
        let content: AnyElement = if scrolls_itself {
            div()
                .flex_1()
                .min_h_0()
                .px(px_rems(16))
                .pb(px_rems(12))
                .child(content)
                .into_any_element()
        } else {
            div()
                .id("settings-body")
                .flex_1()
                .min_h_0()
                .overflow_y_scroll()
                .track_scroll(&self.scroll)
                .px(px_rems(28))
                .pb(px_rems(24))
                .child(div().w_full().max_w(px_rems(OPTIONS_MAX_PX)).child(content))
                .into_any_element()
        };
        v_flex()
            .flex_1()
            .min_w_0()
            .h_full()
            .child(heading)
            .child(content)
            .child(crate::panel_frame::key_bar(t, shortcuts, omitted).px(px_rems(28)))
    }
}

/// The section to open at start for a check: only in a window run off
/// screen (`NAVAK_TEST_OFFSCREEN=1`), never in the owner's own run.
fn test_section(offscreen: Option<&str>, section: Option<String>) -> Option<String> {
    if offscreen != Some("1") {
        return None;
    }
    section.filter(|id| !id.trim().is_empty())
}

/// The size of the screen in a window `viewport` large: as large as it
/// gets, less a margin round it in a small window. Its height also keeps
/// clear of the window's top bar and of the message field at the foot, so
/// in a short window the screen never covers the field.
pub fn screen_size(viewport: (f32, f32)) -> (f32, f32) {
    let fit = |want: f32, room: f32| want.min((room - 2. * MARGIN_PX).max(320.));
    (
        fit(WIDTH_PX, viewport.0),
        HEIGHT_PX
            .min(band(viewport.1) - 2. * BAND_MARGIN_PX)
            .max(320.),
    )
}

/// The room between the top bar and the message field.
fn band(height: f32) -> f32 {
    (height - TOP_BAR_PX - FIELD_PX).max(0.)
}

/// Where the screen's top edge goes in a window `height` tall: centred in
/// the room between the top bar and the message field.
pub fn screen_top(height: f32) -> f32 {
    let (_, h) = screen_size((WIDTH_PX, height));
    (TOP_BAR_PX + (band(height) - h) / 2.).max(0.)
}

impl Render for SettingsView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        self.take_pending(window, cx);
        if !self.open {
            return div();
        }
        let tokens = *cx.tokens();
        let t = &tokens;
        let viewport = window.viewport_size();
        let (w, h) = screen_size((f32::from(viewport.width), f32::from(viewport.height)));
        let top = screen_top(f32::from(viewport.height));
        let list = self.list(t, cx);
        let body = self.body(t, window, cx);
        div().absolute().top_0().left_0().size_full().child(
            div()
                .id("settings-layer")
                .absolute()
                .top_0()
                .left_0()
                .size_full()
                .flex()
                .items_start()
                .justify_center()
                .pt(px(top))
                .bg(scrim(t))
                .occlude()
                .on_mouse_down(
                    MouseButton::Left,
                    cx.listener(|this, _, window, cx| this.close(window, cx)),
                )
                .child(
                    h_flex()
                        .id("settings-screen")
                        .role(gpui_kit::Role::Dialog)
                        .aria_label(self.strings.settings.title)
                        .key_context(SETTINGS_CONTEXT)
                        .track_focus(&self.focus)
                        .on_action(cx.listener(|this, _: &CloseSettings, window, cx| {
                            let section = this.cursor.section();
                            if let Some(at) =
                                this.sections.get_mut(section).and_then(|s| s.escape(cx))
                            {
                                let count = this.options(cx);
                                this.cursor.point(at, count);
                                cx.notify();
                            } else {
                                this.close(window, cx);
                            }
                        }))
                        .on_action(cx.listener(|this, _: &SettingsUp, window, cx| {
                            this.step(false, window, cx);
                        }))
                        .on_action(cx.listener(|this, _: &SettingsDown, window, cx| {
                            this.step(true, window, cx);
                        }))
                        .on_action(cx.listener(|this, _: &SettingsInto, window, cx| {
                            let options = this.options(cx);
                            if this.cursor.enter(options) {
                                this.moved(this.cursor.section(), window, cx);
                            }
                        }))
                        .on_action(cx.listener(|this, _: &SettingsBack, _, cx| {
                            this.cursor.leave();
                            cx.notify();
                        }))
                        .on_action(cx.listener(|this, _: &SettingsApply, window, cx| {
                            this.apply(window, cx);
                        }))
                        .on_action(cx.listener(|this, _: &SettingsNextSection, window, cx| {
                            this.cycle(true, window, cx);
                        }))
                        .on_action(
                            cx.listener(|this, _: &SettingsPreviousSection, window, cx| {
                                this.cycle(false, window, cx);
                            }),
                        )
                        .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                        .w(px(w))
                        .h(px(h))
                        .overflow_hidden()
                        .rounded(t.radius.xl)
                        .bg(t.surface.canvas)
                        .border_1()
                        .border_color(t.card.border)
                        .shadow(t.shadow.card())
                        .text_color(t.text.primary)
                        .child(list)
                        .child(body),
                ),
        )
    }
}

/// The dimming under the screen: the canvas colour's opposite, faint.
fn scrim(t: &NavakTokens) -> gpui_kit::Hsla {
    // Local: the theme has no role for an overlay's backdrop.
    if t.is_dark() {
        gpui_kit::hsla(0., 0., 0., 0.6)
    } else {
        gpui_kit::hsla(0., 0., 0., 0.18)
    }
}

/// `Ctrl+,` on the window's root: it works wherever focus is.
pub fn window_keys(view: &gpui_kit::Entity<SettingsView>, element: Div) -> Div {
    let view = view.clone();
    let providers = view.clone();
    element
        .on_action(move |_: &ShowSettings, window, cx| {
            view.update(cx, |this, cx| this.toggle(window, cx));
        })
        .on_action(move |_: &ShowProviders, window, cx| {
            providers.update(cx, |this, cx| this.open(Some("providers"), window, cx));
        })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_screen_fits_a_small_window_and_stops_growing_in_a_large_one() {
        assert_eq!(screen_size((1440., 900.)), (WIDTH_PX, HEIGHT_PX));
        assert_eq!(screen_size((1920., 1080.)), (WIDTH_PX, HEIGHT_PX));
        let (w, h) = screen_size((900., 560.));
        assert_eq!((w, h), (820., 334.));
        let (w, _) = screen_size((200., 200.));
        assert_eq!(w, 320., "never narrower than its list and a column");
    }

    #[test]
    fn the_test_section_opens_only_off_screen() {
        let section = || Some("keys".to_owned());
        assert_eq!(test_section(Some("1"), section()), section());
        assert_eq!(test_section(None, section()), None);
        assert_eq!(test_section(Some("0"), section()), None);
        assert_eq!(test_section(Some("1"), Some("  ".to_owned())), None);
        assert_eq!(test_section(Some("1"), None), None);
    }

    #[test]
    fn in_a_short_window_the_screen_stays_above_the_message_field() {
        for height in [700., 800., 900., 1080.] {
            let (_, h) = screen_size((1100., height));
            let top = screen_top(height);
            assert!(top >= TOP_BAR_PX, "{height}: under the top bar");
            assert!(
                top + h <= height - FIELD_PX,
                "{height}: the screen ends at {} over a field from {}",
                top + h,
                height - FIELD_PX
            );
        }
        // A tall window still gets the whole screen.
        assert_eq!(screen_size((1440., 900.)).1, HEIGHT_PX);
    }
}
