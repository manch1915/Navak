use gpui_kit::Hsla;
use gpui_kit::component::{ThemeConfig, ThemeMode};

use super::color::{self, contrast, luminance};

use super::data::{self, ThemeDataError};
use super::metrics::{self, TextRole, Typography};
use super::tokens::{NavakTokens, StateColors};
use super::{
    AccentChoice, AccentError, Appearance, ContrastPalette, Density, MONO_FONT, REFERENCE_REM_PX,
    RoleSource, SystemColor, ThemeChoice, UI_FONT, accent, contrast,
};

const TEXT: f32 = color::TEXT_CONTRAST;
const NON_TEXT: f32 = color::NON_TEXT_CONTRAST;

/// The pairs Navak paints, with the ratio each must reach.
///
/// `text.disabled`, `text.faint`, `border.hairline`, `border.strong`,
/// `card.border`, `attention.outline`, `accent.ring`, `journal.line` and
/// `kbd.border` are left out on purpose: WCAG exempts inactive controls
/// (1.4.3) and purely decorative lines (1.4.11), and the roles are
/// documented to be used for nothing else. The lines are translucent, which
/// this formula (opaque colours) could not judge anyway.
fn required_pairs(t: &NavakTokens) -> Vec<(String, Hsla, Hsla, f32)> {
    let surfaces = [
        ("surface.app", t.surface.app),
        ("surface.panel", t.surface.panel),
        ("surface.canvas", t.surface.canvas),
        ("surface.raised", t.surface.raised),
        ("surface.hover", t.surface.hover),
        ("surface.selected", t.surface.selected),
        ("card.background", t.card.background),
    ];
    let on_surfaces = [
        ("text.primary", t.text.primary, TEXT),
        ("text.secondary", t.text.secondary, TEXT),
        ("text.tertiary", t.text.tertiary, TEXT),
        ("text.accent", t.text.accent, TEXT),
        ("signal.success", t.signal.success, TEXT),
        ("signal.danger", t.signal.danger, TEXT),
        ("attention.text", t.attention.text, TEXT),
        ("diff.added_text", t.diff.added_text, TEXT),
        ("diff.removed_text", t.diff.removed_text, TEXT),
        ("syntax.keyword", t.syntax.keyword, TEXT),
        ("syntax.type", t.syntax.type_name, TEXT),
        ("syntax.function", t.syntax.function, TEXT),
        ("syntax.string", t.syntax.string, TEXT),
        ("syntax.number", t.syntax.number, TEXT),
        ("syntax.comment", t.syntax.comment, TEXT),
        ("border.control", t.border.control, NON_TEXT),
        ("border.focus", t.border.focus, NON_TEXT),
        ("attention.border", t.attention.border, NON_TEXT),
        ("journal.node", t.journal.node, NON_TEXT),
        ("session.working.icon", t.session.working.icon, NON_TEXT),
        ("session.waiting.icon", t.session.waiting.icon, NON_TEXT),
        ("session.sleeping.icon", t.session.sleeping.icon, NON_TEXT),
        ("session.error.icon", t.session.error.icon, NON_TEXT),
        ("agent.claude", t.agent.claude, NON_TEXT),
    ];
    let mut pairs = Vec::new();
    for (fg_name, fg, ratio) in on_surfaces {
        for (bg_name, bg) in surfaces {
            pairs.push((format!("{fg_name} on {bg_name}"), fg, bg, ratio));
        }
    }
    // Tinted backgrounds of the new roles and what is painted on them.
    let text_levels = [
        ("text.primary", t.text.primary),
        ("text.secondary", t.text.secondary),
        ("text.tertiary", t.text.tertiary),
    ];
    let tinted = [
        ("attention.row", t.attention.row),
        ("attention.card", t.attention.card),
        ("card.inset", t.card.inset),
        ("diff.added", t.diff.added),
        ("diff.removed", t.diff.removed),
        ("kbd.background", t.kbd.background),
        ("surface.fill", t.surface.fill),
        ("surface.well", t.surface.well),
    ];
    for (bg_name, bg) in tinted {
        for (fg_name, fg) in text_levels {
            pairs.push((format!("{fg_name} on {bg_name}"), fg, bg, TEXT));
        }
    }
    for (fg_name, fg) in [
        ("syntax.keyword", t.syntax.keyword),
        ("syntax.type", t.syntax.type_name),
        ("syntax.function", t.syntax.function),
        ("syntax.string", t.syntax.string),
        ("syntax.number", t.syntax.number),
        ("syntax.comment", t.syntax.comment),
        ("diff.added_text", t.diff.added_text),
        ("diff.removed_text", t.diff.removed_text),
    ] {
        pairs.push((format!("{fg_name} on card.inset"), fg, t.card.inset, TEXT));
    }
    for (bg_name, bg) in [
        ("attention.row", t.attention.row),
        ("attention.card", t.attention.card),
    ] {
        pairs.push((
            format!("attention.text on {bg_name}"),
            t.attention.text,
            bg,
            TEXT,
        ));
        pairs.push((
            format!("session.waiting.icon on {bg_name}"),
            t.session.waiting.icon,
            bg,
            NON_TEXT,
        ));
    }
    pairs.push((
        "attention.border on attention.card".into(),
        t.attention.border,
        t.attention.card,
        NON_TEXT,
    ));
    for (fg_name, fg, bg_name, bg) in [
        (
            "signal.success",
            t.signal.success,
            "card.inset",
            t.card.inset,
        ),
        (
            "signal.success",
            t.signal.success,
            "diff.added",
            t.diff.added,
        ),
        (
            "diff.removed_text",
            t.diff.removed_text,
            "diff.removed",
            t.diff.removed,
        ),
    ] {
        pairs.push((format!("{fg_name} on {bg_name}"), fg, bg, TEXT));
    }
    for (name, fill) in [
        ("attention.solid", t.attention.solid),
        ("attention.solid_hover", t.attention.solid_hover),
    ] {
        pairs.push((
            format!("attention.on_solid on {name}"),
            t.attention.on_solid,
            fill,
            TEXT,
        ));
    }
    let states: [(&str, StateColors); 4] = [
        ("working", t.session.working),
        ("waiting", t.session.waiting),
        ("sleeping", t.session.sleeping),
        ("error", t.session.error),
    ];
    for (name, state) in states {
        pairs.push((
            format!("session.{name}.label_text on its label"),
            state.label_text,
            state.label,
            TEXT,
        ));
        pairs.push((
            format!("session.{name}.icon on its label"),
            state.icon,
            state.label,
            NON_TEXT,
        ));
    }
    for (name, fill) in [
        ("accent.solid", t.accent.solid),
        ("accent.solid_hover", t.accent.solid_hover),
    ] {
        pairs.push((
            format!("accent.on_solid on {name}"),
            t.accent.on_solid,
            fill,
            TEXT,
        ));
    }
    pairs
}

fn failures(tokens: &NavakTokens) -> Vec<String> {
    failures_at(tokens, TEXT)
}

/// Like [`failures`], with text held to `text` instead of 4.5.
fn failures_at(tokens: &NavakTokens, text: f32) -> Vec<String> {
    required_pairs(tokens)
        .into_iter()
        .filter_map(|(name, fg, bg, ratio)| {
            let ratio = if ratio == TEXT { text } else { ratio };
            let got = contrast(fg, bg);
            (got < ratio).then(|| format!("{name}: {got:.2} < {ratio}"))
        })
        .collect()
}

fn themes() -> data::ThemePair {
    match data::embedded() {
        Ok(themes) => themes,
        Err(error) => panic!("embedded themes do not parse: {error}"),
    }
}

fn hex(value: &str) -> Hsla {
    match gpui_kit::component::try_parse_color(value) {
        Ok(color) => color,
        Err(error) => panic!("{value}: {error}"),
    }
}

#[test]
fn contrast_formula_matches_known_values() {
    assert!((contrast(hex("#000000"), hex("#ffffff")) - 21.0).abs() < 0.01);
    assert!((contrast(hex("#777777"), hex("#ffffff")) - 4.48).abs() < 0.01);
    assert!((contrast(hex("#ffffff"), hex("#ffffff")) - 1.0).abs() < 0.001);
}

#[test]
fn every_used_pair_meets_wcag_aa_in_both_themes() {
    let themes = themes();
    let mut failed = Vec::new();
    for (mode, data) in [("dark", &themes.dark), ("light", &themes.light)] {
        failed.extend(
            failures(&data.tokens)
                .into_iter()
                .map(|line| format!("{mode}: {line}")),
        );
    }
    assert!(
        failed.is_empty(),
        "contrast below WCAG AA:\n{}",
        failed.join("\n")
    );
}

#[test]
fn library_text_pairs_meet_wcag_aa_in_both_themes() {
    let themes = themes();
    for (mode, data) in [("dark", &themes.dark), ("light", &themes.light)] {
        let colors = library_colors(&data.config);
        let pairs = [
            ("foreground", "background"),
            ("muted.foreground", "background"),
            ("foreground", "muted.background"),
            ("primary.foreground", "primary.background"),
            ("primary.foreground", "primary.hover.background"),
            ("danger.foreground", "danger.background"),
            ("success.foreground", "success.background"),
            ("warning.foreground", "warning.background"),
            ("popover.foreground", "popover.background"),
            ("sidebar.foreground", "sidebar.background"),
            ("accent.foreground", "accent.background"),
            ("secondary.foreground", "secondary.background"),
            ("muted.foreground", "title_bar.background"),
            ("muted.foreground", "status_bar.background"),
            ("button.danger.foreground", "button.danger.background"),
            ("button.danger.foreground", "button.danger.hover.background"),
            (
                "button.danger.foreground",
                "button.danger.active.background",
            ),
        ];
        for (fg, bg) in pairs {
            let ratio = contrast(colors(fg), colors(bg));
            assert!(ratio >= TEXT, "{mode}: {fg} on {bg}: {ratio:.2}");
        }
        let ratio = contrast(colors("input.border"), colors("background"));
        assert!(ratio >= NON_TEXT, "{mode}: input.border: {ratio:.2}");
    }
    // The light theme sets the pressed and selected fill of default buttons
    // (the gallery's segments); their text is the theme foreground.
    let colors = library_colors(&themes.light.config);
    let ratio = contrast(colors("foreground"), colors("button.active.background"));
    assert!(ratio >= TEXT, "light: selected segment: {ratio:.2}");
}

/// A colour of the library half, read back from the parsed config.
fn library_colors(config: &ThemeConfig) -> impl Fn(&str) -> Hsla {
    let value = serde_json::to_value(&config.colors).unwrap_or_default();
    move |key: &str| match value.get(key).and_then(serde_json::Value::as_str) {
        Some(color) => hex(color),
        None => panic!("library colour {key} is not set"),
    }
}

#[test]
fn both_themes_parse_from_embedded_data_and_differ() {
    let themes = themes();
    assert_eq!(themes.dark.config.mode, ThemeMode::Dark);
    assert_eq!(themes.light.config.mode, ThemeMode::Light);
    assert_ne!(themes.dark.tokens, themes.light.tokens);
    assert_ne!(themes.dark.config.name, themes.light.config.name);
    // The frame is the canvas itself; the side surfaces step away from it:
    // lighter on the black canvas, darker on the white one.
    let dark = themes.dark.tokens.surface;
    assert_eq!(dark.app, dark.canvas);
    assert!(luminance(dark.canvas) < luminance(dark.panel));
    assert!(luminance(dark.panel) < luminance(dark.fill));
    let light = themes.light.tokens.surface;
    assert_eq!(light.app, light.canvas);
    assert!(luminance(light.panel) < luminance(light.canvas));
    assert!(luminance(light.fill) < luminance(light.panel));
}

#[test]
fn every_library_colour_key_is_known_to_the_library() {
    // serde ignores unknown keys, so a typo in `colors` would silently leave
    // the library default in place. Every key written must come back out.
    let source: serde_json::Value =
        match serde_json::from_str(include_str!("../../themes/navak.json")) {
            Ok(value) => value,
            Err(error) => panic!("{error}"),
        };
    let themes = themes();
    let parsed = [&themes.dark.config, &themes.light.config];
    let written = source["themes"].as_array().cloned().unwrap_or_default();
    assert_eq!(written.len(), 2);
    for theme in &written {
        let config = parsed
            .iter()
            .find(|config| Some(config.name.as_ref()) == theme["name"].as_str());
        let Some(config) = config else {
            panic!("theme {} not parsed", theme["name"]);
        };
        let back = serde_json::to_value(&config.colors).unwrap_or_default();
        let Some(keys) = theme["colors"].as_object() else {
            panic!("no colors in {}", theme["name"]);
        };
        for key in keys.keys() {
            assert!(
                back.get(key).is_some_and(|value| !value.is_null()),
                "{}: library does not know colour key {key}",
                theme["name"]
            );
        }
    }
}

#[test]
fn library_radii_match_the_role_radii() {
    let themes = themes();
    for data in [&themes.dark, &themes.light] {
        let radius = data.tokens.radius;
        assert_eq!(data.config.radius, Some(f32::from(radius.md) as usize));
        assert_eq!(data.config.radius_lg, Some(f32::from(radius.lg) as usize));
    }
}

#[test]
fn a_missing_role_is_an_error() {
    let broken =
        include_str!("../../themes/navak.json").replacen("\"surface.app\": \"@canvas\",", "", 1);
    assert!(matches!(
        data::parse(&broken),
        Err(ThemeDataError::MissingRole { role, .. }) if role == "surface.app"
    ));
}

#[test]
fn an_unknown_role_or_primitive_is_an_error() {
    let typo = include_str!("../../themes/navak.json").replacen(
        "\"surface.panel\": \"@side\"",
        "\"surface.pannel\": \"@side\"",
        1,
    );
    assert!(data::parse(&typo).is_err());
    let unknown = include_str!("../../themes/navak.json").replacen("@canvas", "@canwas", 1);
    assert!(matches!(
        data::parse(&unknown),
        Err(ThemeDataError::UnknownPrimitive { .. })
    ));
}

fn appearance(choice: ThemeChoice, system: ThemeMode) -> Appearance {
    Appearance::new(themes(), choice, system, Density::default())
}

#[test]
fn system_choice_follows_the_system_mode() {
    let mut state = appearance(ThemeChoice::System, ThemeMode::Light);
    let light = *state.tokens();
    assert_eq!(state.mode(), ThemeMode::Light);
    assert!(state.observe_system(ThemeMode::Dark));
    assert_eq!(state.mode(), ThemeMode::Dark);
    assert_ne!(*state.tokens(), light);
    assert!(
        !state.observe_system(ThemeMode::Dark),
        "no change, no reload"
    );
}

#[test]
fn a_fixed_choice_ignores_the_system_mode() {
    let mut state = appearance(ThemeChoice::Dark, ThemeMode::Light);
    let dark = *state.tokens();
    assert_eq!(state.mode(), ThemeMode::Dark);
    assert!(!state.observe_system(ThemeMode::Dark));
    assert!(!state.observe_system(ThemeMode::Light));
    assert_eq!(*state.tokens(), dark);
}

#[test]
fn switching_the_choice_switches_the_active_roles() {
    let mut state = appearance(ThemeChoice::System, ThemeMode::Dark);
    let dark = *state.tokens();
    assert!(state.choose(ThemeChoice::Light));
    let light = *state.tokens();
    assert_ne!(light, dark);
    assert_eq!(light.surface.canvas, themes().light.tokens.surface.canvas);
    assert!(!state.choose(ThemeChoice::Light));
    assert!(state.choose(ThemeChoice::System), "system is dark");
    assert_eq!(*state.tokens(), dark);
}

#[test]
fn default_choice_is_system() {
    assert_eq!(ThemeChoice::default(), ThemeChoice::System);
    assert_eq!(
        ThemeChoice::System.resolve(ThemeMode::Dark),
        ThemeMode::Dark
    );
    assert_eq!(
        ThemeChoice::Light.resolve(ThemeMode::Dark),
        ThemeMode::Light
    );
}

// --- Type scale and density -------------------------------------------------

fn px(length: gpui_kit::Rems) -> f32 {
    length.0 * REFERENCE_REM_PX
}

fn is_whole(value: f32) -> bool {
    value.fract() == 0.
}

#[test]
fn every_length_is_whole_pixels_at_100_percent() {
    // GPUI rasterises glyphs at the requested size and snaps them to whole
    // pixels vertically only; a fractional size or line would blur text and
    // let row edges drift between pixels.
    for density in Density::ALL {
        let metrics = metrics::Metrics::for_density(density);
        for (name, role) in metrics.font.roles() {
            assert!(is_whole(px(role.size)), "{density:?} {name} size");
            assert!(is_whole(px(role.line_height)), "{density:?} {name} line");
        }
        for step in metrics.space.steps() {
            assert!(is_whole(px(step)), "{density:?} space {}", px(step));
        }
        let size = metrics.size;
        for height in [size.row, size.session_row, size.status_bar, size.status_dot] {
            assert!(is_whole(px(height)), "{density:?} height {}", px(height));
        }
    }
}

#[test]
fn type_steps_rise_and_never_go_below_the_minimum() {
    for density in Density::ALL {
        let font = Typography::for_base(density.base_px());
        let size = |role: TextRole| px(role.size);
        assert!(size(font.caption) < size(font.body), "{density:?}");
        assert_eq!(size(font.body), size(font.strong));
        // The feed reads one step above the interface text.
        assert!(size(font.body) < size(font.prose), "{density:?}");
        assert!(size(font.prose) < size(font.subtitle), "{density:?}");
        assert!(size(font.subtitle) < size(font.title), "{density:?}");
        // JetBrains Mono is wide: code sits one pixel under the body.
        assert!(size(font.code) < size(font.body), "{density:?}");
        for (name, role) in font.roles() {
            assert!(
                size(role) >= f32::from(metrics::MIN_TEXT_PX),
                "{density:?} {name} is {} px",
                size(role)
            );
        }
        // Emphasis takes a face the interface family has (Segoe UI has no
        // Medium, so 500 would draw Regular); headings are Semibold.
        assert_eq!(font.strong.weight, super::fonts::EMPHASIS);
        assert!(font.strong.weight > font.body.weight, "{density:?}");
        assert_eq!(font.subtitle.weight, gpui_kit::FontWeight::SEMIBOLD);
        assert_eq!(font.title.weight, gpui_kit::FontWeight::SEMIBOLD);
        assert_eq!(font.body.weight, gpui_kit::FontWeight::NORMAL);
    }
}

#[test]
fn lines_hold_their_text_and_the_feed_reads_loose() {
    for density in Density::ALL {
        let font = Typography::for_base(density.base_px());
        for (name, role) in font.roles() {
            let ratio = px(role.line_height) / px(role.size);
            assert!(
                ratio >= metrics::UI_CONTENT_EM,
                "{density:?} {name}: {ratio}"
            );
        }
        let tight = px(font.body.line_height) / px(font.body.size);
        let loose = px(font.prose.line_height) / px(font.prose.size);
        // Interface text sits on a tighter line than the feed's prose.
        assert!(tight < loose, "{density:?} body {tight}, prose {loose}");
        assert!(loose >= metrics::PROSE_LEADING, "{density:?} prose {loose}");
        // Code keeps the loose leading of the feed (12 px text, 18 px line).
        let code = px(font.code.line_height) / px(font.code.size);
        assert!(code >= metrics::PROSE_LEADING, "{density:?} code {code}");
    }
}

#[test]
fn the_scale_follows_its_base() {
    // Segoe UI at a 14 px base: the feed reads 15 on 23, as the owner's
    // reference app does.
    assert_eq!(Density::Standard.base_px(), 14);
    let standard = Typography::for_base(14);
    assert_eq!(px(standard.body.size), 14.);
    assert_eq!(px(standard.caption.size), 13.);
    assert_eq!(px(standard.body.line_height), 20.);
    assert_eq!(px(standard.prose.size), 15.);
    assert_eq!(px(standard.prose.line_height), 23.);
    assert_eq!(px(standard.subtitle.size), 17.);
    assert_eq!(px(standard.title.size), 19.);
    assert_eq!(px(standard.code.size), 13.);
    assert_eq!(px(standard.code.line_height), 20.);
    // A larger base moves every step up, not just the body.
    let larger = Typography::for_base(16);
    for ((name, small), (_, large)) in standard.roles().into_iter().zip(larger.roles()) {
        assert!(px(large.size) > px(small.size), "{name}");
    }
}

#[test]
fn spacing_sits_on_the_grid_and_rises() {
    for density in Density::ALL {
        let steps = metrics::Metrics::for_density(density).space.steps().map(px);
        for pair in steps.windows(2) {
            assert!(pair[0] <= pair[1], "{density:?} {steps:?}");
        }
        assert!(steps[0] < steps[6], "{density:?}");
        // 4 px grid; only the steps below the group gap may use the 2 px half.
        for (index, step) in steps.iter().enumerate() {
            assert_eq!(step % 2., 0., "{density:?} {steps:?}");
            if index >= 4 {
                assert_eq!(step % 4., 0., "{density:?} {steps:?}");
            }
        }
    }
}

#[test]
fn rows_hold_their_text() {
    for density in Density::ALL {
        let metrics = metrics::Metrics::for_density(density);
        let (font, space, size) = (metrics.font, metrics.space, metrics.size);
        let one_line = px(font.body.line_height) + 2. * px(space.xxs);
        assert!(px(size.row) >= one_line, "{density:?} row");
        let two_lines =
            px(font.strong.line_height) + px(font.caption.line_height) + 2. * px(space.xs);
        assert!(px(size.session_row) >= two_lines, "{density:?} session row");
        assert!(
            px(size.status_bar) >= px(font.caption.line_height) + 2. * px(space.xxs),
            "{density:?} status bar"
        );
        // WCAG 2.5.8: targets of at least 24 x 24.
        assert!(px(size.row) >= 24., "{density:?}");
    }
}

#[test]
fn densities_differ_and_are_ordered() {
    let [compact, standard, comfortable] = Density::ALL.map(metrics::Metrics::for_density);
    assert_ne!(compact, standard);
    assert_ne!(standard, comfortable);
    let lengths = |m: &metrics::Metrics| -> Vec<f32> {
        let mut all: Vec<f32> = m.font.roles().iter().map(|(_, r)| px(r.size)).collect();
        all.extend(m.font.roles().iter().map(|(_, r)| px(r.line_height)));
        all.extend(m.space.steps().map(px));
        all.extend([m.size.row, m.size.session_row, m.size.status_bar].map(px));
        all
    };
    for (tighter, looser) in [(&compact, &standard), (&standard, &comfortable)] {
        for (a, b) in lengths(tighter).into_iter().zip(lengths(looser)) {
            assert!(a <= b, "{a} > {b}");
        }
        assert!(px(tighter.font.body.size) < px(looser.font.body.size));
        assert!(px(tighter.size.row) < px(looser.size.row));
    }
    assert_eq!(Density::default(), Density::Standard);
}

#[test]
fn themes_name_the_fonts_and_the_reference_rem() {
    let themes = themes();
    for data in [&themes.dark, &themes.light] {
        let config = &data.config;
        assert_eq!(config.font_size, Some(REFERENCE_REM_PX));
        assert_eq!(config.font_family.as_deref(), Some(UI_FONT));
        assert_eq!(config.mono_font_family.as_deref(), Some(MONO_FONT));
        assert_eq!(data.tokens.font.code.family, MONO_FONT);
        assert_eq!(data.tokens.font.body.family, UI_FONT);
    }
}

#[test]
fn switching_the_density_keeps_the_colours() {
    let mut state = appearance(ThemeChoice::Dark, ThemeMode::Dark);
    let standard = *state.tokens();
    assert!(state.set_density(Density::Compact));
    let compact = *state.tokens();
    assert_eq!(compact.surface, standard.surface);
    assert_eq!(compact.text, standard.text);
    assert_ne!(compact.font, standard.font);
    assert_eq!(
        compact.space,
        metrics::Metrics::for_density(Density::Compact).space
    );
    assert!(!state.set_density(Density::Compact));
    // A theme switch keeps the density.
    assert!(state.choose(ThemeChoice::Light));
    assert_eq!(state.tokens().font, compact.font);
    assert_eq!(state.density(), Density::Compact);
}

#[test]
fn the_zoom_moves_only_the_library_rem() {
    let mut state = appearance(ThemeChoice::Dark, ThemeMode::Dark);
    let (light, dark) = state.configs();
    assert_eq!(dark.font_size, Some(REFERENCE_REM_PX));
    assert_eq!(light.font_size, Some(REFERENCE_REM_PX));
    let tokens = *state.tokens();

    assert!(state.set_scale(super::UiScale::STEPS[5]));
    let (light, dark) = state.configs();
    assert_eq!(light.font_size, Some(24.));
    assert_eq!(dark.font_size, Some(24.));
    assert_eq!(
        dark.colors.background,
        themes().dark.config.colors.background
    );
    // Navak's roles are rems: the zoom reaches them through the window rem.
    assert_eq!(*state.tokens(), tokens);
    assert!(!state.set_scale(super::UiScale::STEPS[5]));

    assert!(state.set_scale(super::UiScale::DEFAULT));
    assert_eq!(state.configs().1.font_size, Some(REFERENCE_REM_PX));
}

#[test]
fn zoom_steps_cover_80_to_150_percent_and_stop_at_the_ends() {
    use super::UiScale;
    let percents: Vec<u16> = UiScale::STEPS.iter().map(|s| s.percent()).collect();
    assert_eq!(percents, [80, 90, 100, 110, 125, 150]);
    assert_eq!(UiScale::STEPS[0].smaller(), UiScale::STEPS[0]);
    assert_eq!(UiScale::STEPS[5].larger(), UiScale::STEPS[5]);
    assert_eq!(UiScale::DEFAULT.larger().percent(), 110);
    assert_eq!(UiScale::DEFAULT.smaller().percent(), 90);
    assert!((UiScale::STEPS[0].rem_px() - 12.8).abs() < 1e-4);
}

#[test]
fn grayscale_turns_every_colour_grey_and_keeps_every_contrast() {
    for (choice, mode) in [
        (ThemeChoice::Dark, ThemeMode::Dark),
        (ThemeChoice::Light, ThemeMode::Light),
    ] {
        let mut state = appearance(choice, mode);
        assert!(state.set_grayscale(true));
        let tokens = *state.tokens();
        assert!(failures(&tokens).is_empty(), "{:?}", failures(&tokens));
        for (name, fg, bg, _) in required_pairs(&tokens) {
            assert_eq!(fg.s, 0., "{name}");
            assert_eq!(bg.s, 0., "{name}");
        }
        let (light, dark) = state.configs();
        for config in [light, dark] {
            let value = serde_json::to_value(&config.colors).unwrap_or_default();
            let colours = value.as_object().map(|map| map.len()).unwrap_or_default();
            assert!(colours > 0);
            for (key, value) in value.as_object().into_iter().flatten() {
                if let Some(text) = value.as_str() {
                    assert_eq!(hex(text).s, 0., "{key} = {text}");
                }
            }
        }
        assert!(state.set_grayscale(false));
        assert_ne!(state.tokens().accent.solid.s, 0.);
    }
}

// --- High contrast and the system accent --------------------------------------

/// Windows asks contrast themes for about 7:1 (WCAG AAA) between text and
/// its background; ours must keep what the system colours give.
const CONTRAST_TEXT: f32 = 7.0;

fn contrast_palettes() -> [(&'static str, ContrastPalette); 2] {
    [
        ("black", ContrastPalette::windows_black()),
        ("white", ContrastPalette::windows_white()),
    ]
}

#[test]
fn the_contrast_theme_meets_7_to_1_for_every_text_pair_on_both_windows_themes() {
    for (name, palette) in contrast_palettes() {
        let tokens = match contrast::tokens(&palette) {
            Ok(tokens) => tokens,
            Err(error) => panic!("{name}: {error}"),
        };
        let failed = failures_at(&tokens, CONTRAST_TEXT);
        assert!(failed.is_empty(), "{name}:\n{}", failed.join("\n"));
        // One background: regions differ by lines, not by shade.
        assert_eq!(tokens.surface.app, tokens.surface.canvas, "{name}");
        assert_eq!(tokens.surface.panel, tokens.surface.raised, "{name}");
        assert!(contrast(tokens.border.hairline, tokens.surface.canvas) >= NON_TEXT);
        // The states keep four different glyph colours.
        let icons = [
            tokens.session.waiting.icon,
            tokens.session.working.icon,
            tokens.session.sleeping.icon,
            tokens.session.error.icon,
        ];
        for (i, a) in icons.iter().enumerate() {
            for b in &icons[i + 1..] {
                assert_ne!(a, b, "{name}");
            }
        }
    }
}

#[test]
fn the_contrast_theme_sets_every_library_colour_from_the_palette() {
    let themes = themes();
    for (name, palette) in contrast_palettes() {
        let base = if palette.mode().is_dark() {
            &themes.dark.config
        } else {
            &themes.light.config
        };
        let config = match contrast::config(&palette, base) {
            Ok(config) => config,
            Err(error) => panic!("{name}: {error}"),
        };
        assert_eq!(config.mode, palette.mode());
        let allowed: Vec<String> = [
            palette.window,
            palette.window_text,
            palette.hotlight,
            palette.gray_text,
            palette.highlight,
            palette.highlight_text,
            palette.button_face,
            palette.button_text,
        ]
        .into_iter()
        .map(color::hex)
        .collect();
        let value = serde_json::to_value(&config.colors).unwrap_or_default();
        for (key, value) in value.as_object().into_iter().flatten() {
            let Some(text) = value.as_str() else {
                panic!("{name}: {key} is not set");
            };
            // Translucent layers keep the system colour underneath.
            let opaque = text.get(..7).unwrap_or(text);
            assert!(
                allowed.iter().any(|c| c == opaque),
                "{name}: {key} = {text}"
            );
        }
        let colors = library_colors(&config);
        for (fg, bg) in [
            ("foreground", "background"),
            ("muted.foreground", "background"),
            ("primary.foreground", "primary.background"),
            ("accent.foreground", "accent.background"),
            ("button.foreground", "button.background"),
            ("button.danger.foreground", "button.danger.background"),
            ("link", "background"),
            ("popover.foreground", "popover.background"),
            ("sidebar.foreground", "sidebar.background"),
            ("secondary.foreground", "secondary.background"),
        ] {
            let ratio = contrast(colors(fg), colors(bg));
            assert!(ratio >= CONTRAST_TEXT, "{name}: {fg} on {bg}: {ratio:.2}");
        }
        for key in ["input.border", "border", "ring"] {
            let ratio = contrast(colors(key), colors("background"));
            assert!(ratio >= NON_TEXT, "{name}: {key}: {ratio:.2}");
        }
    }
}

#[test]
fn the_contrast_theme_follows_the_system_and_can_be_forced() {
    let mut state = appearance(ThemeChoice::System, ThemeMode::Light);
    assert!(!state.is_high_contrast());
    let white = ContrastPalette::windows_white();
    assert!(state.observe_system_contrast(Some(white)));
    assert!(state.is_high_contrast());
    assert!(!state.contrast_is_builtin());
    assert_eq!(state.tokens().surface.canvas, white.window);
    assert_eq!(
        state.role_source("text.accent"),
        RoleSource::System(SystemColor::Hotlight)
    );
    // A fixed light theme ignores the system's contrast theme.
    assert!(state.choose(ThemeChoice::Light));
    assert!(!state.is_high_contrast());
    assert_eq!(state.role_source("text.accent"), RoleSource::Theme);
    // Forced without one in the system: Windows' black theme, built in.
    assert!(state.observe_system_contrast(None));
    assert!(state.choose(ThemeChoice::HighContrast));
    assert!(state.contrast_is_builtin());
    assert_eq!(state.mode(), ThemeMode::Dark);
    assert_eq!(
        state.tokens().surface.canvas,
        ContrastPalette::windows_black().window
    );
    let (_, dark) = state.configs();
    assert_eq!(dark.name.as_ref(), "Navak High Contrast");
}

/// Ten accents: Windows' defaults, the extremes and the hard cases.
const ACCENTS: [(&str, u32); 10] = [
    ("windows blue", 0x0078d7),
    ("red", 0xe81123),
    ("green", 0x107c10),
    ("purple", 0x881798),
    ("orange", 0xff8c00),
    ("teal", 0x00b7c3),
    ("yellow", 0xffff00),
    ("navy", 0x000080),
    ("white", 0xffffff),
    ("black", 0x000000),
];

#[test]
fn a_system_accent_meets_the_thresholds_in_both_themes_or_is_refused() {
    let themes = themes();
    for (name, value) in ACCENTS {
        let accent: Hsla = gpui_kit::rgb(value).into();
        for (mode, base) in [("dark", themes.dark.tokens), ("light", themes.light.tokens)] {
            match accent::derive(accent, &base) {
                Ok(roles) => {
                    let tokens = roles.apply(base);
                    let failed = failures(&tokens);
                    assert!(
                        failed.is_empty(),
                        "{name} in {mode}:\n{}",
                        failed.join("\n")
                    );
                    // Still the user's colour: the hue survives.
                    assert!((roles.text.h - accent.h).abs() < 0.01, "{name} in {mode}");
                }
                Err(error) => {
                    assert!(
                        matches!(name, "white" | "black"),
                        "{name} in {mode} refused: {error}"
                    );
                }
            }
        }
    }
    for value in [0xffffff, 0x000000] {
        let accent: Hsla = gpui_kit::rgb(value).into();
        assert_eq!(
            accent::derive(accent, &themes.dark.tokens),
            Err(AccentError::Achromatic)
        );
    }
}

#[test]
fn a_refused_accent_keeps_navaks_own() {
    let mut state = appearance(ThemeChoice::Light, ThemeMode::Light);
    let own = *state.tokens();
    assert!(state.set_accent(AccentChoice::System));
    assert!(state.observe_system_accent(Some(gpui_kit::rgb(0xffffff).into())));
    assert_eq!(state.tokens().accent, own.accent);
    assert_eq!(state.accent_refused(), Some(AccentError::Achromatic));
    assert!(state.observe_system_accent(Some(gpui_kit::rgb(0xe81123).into())));
    assert_ne!(state.tokens().accent, own.accent);
    assert_eq!(state.accent_refused(), None);
    assert_eq!(state.role_source("accent.solid"), RoleSource::SystemAccent);
    let (light, _) = state.configs();
    let primary = library_colors(&light)("primary.background");
    assert_eq!(color::hex(primary), color::hex(state.tokens().accent.solid));
}

// --- The "Signal + Harbor" look ---------------------------------------------

#[test]
fn the_selected_row_is_told_from_its_list_and_from_hover() {
    // The selected row stands off the list it sits on (a lighter tone in the
    // dark theme, the white canvas in the light one) and differs from the
    // pointer's tone, so selection and hover never read alike.
    let themes = themes();
    for tokens in [themes.dark.tokens, themes.light.tokens] {
        assert_ne!(tokens.surface.selected, tokens.surface.panel);
        assert_ne!(tokens.surface.selected, tokens.surface.hover);
    }
}

/// Primary text reads at AAA (7:1) on every surface of both themes, the
/// secondary and tertiary levels at AA (4.5:1); hairlines show but stay
/// quiet. The dark theme is grey on grey, not white on black: the owner
/// found pure black under near-white text too harsh.
#[test]
fn text_reads_on_every_surface_and_the_dark_theme_is_not_black_on_white() {
    let themes = themes();
    for (mode, t) in [("dark", themes.dark.tokens), ("light", themes.light.tokens)] {
        let surfaces = [
            ("app", t.surface.app),
            ("panel", t.surface.panel),
            ("canvas", t.surface.canvas),
            ("raised", t.surface.raised),
            ("hover", t.surface.hover),
            ("selected", t.surface.selected),
            ("fill", t.surface.fill),
            ("well", t.surface.well),
            ("card", t.card.background),
        ];
        for (name, bg) in surfaces {
            let primary = contrast(t.text.primary, bg);
            assert!(primary >= 7., "{mode}: primary on {name}: {primary:.2}");
            for (level, fg) in [
                ("secondary", t.text.secondary),
                ("tertiary", t.text.tertiary),
            ] {
                let ratio = contrast(fg, bg);
                assert!(ratio >= TEXT, "{mode}: {level} on {name}: {ratio:.2}");
            }
        }
        // Text levels step down: primary, secondary, tertiary, faint.
        let canvas = t.surface.canvas;
        let levels = [
            t.text.primary,
            t.text.secondary,
            t.text.tertiary,
            t.text.faint,
        ]
        .map(|fg| contrast(fg, canvas));
        assert!(
            levels.windows(2).all(|pair| pair[0] > pair[1]),
            "{mode}: {levels:?}"
        );
        // Lines: visible against the canvas and the panel, never loud.
        for (name, line) in [("hairline", t.border.hairline), ("strong", t.border.strong)] {
            for bg in [t.surface.canvas, t.surface.panel] {
                let ratio = contrast(line, bg);
                assert!((1.1..2.).contains(&ratio), "{mode}: {name}: {ratio:.2}");
            }
        }
    }
    let dark = themes.dark.tokens;
    // Not pure black and white: dark grey surfaces, off-white text, and
    // the softer pair stays well under the 21:1 of black and white.
    assert!(
        luminance(dark.surface.canvas) > 0.005,
        "dark canvas is black"
    );
    assert!(luminance(dark.text.primary) < 0.85, "dark text is white");
    let top = contrast(dark.text.primary, dark.surface.canvas);
    assert!(top < 16., "dark text on canvas is harsh: {top:.2}");
    // Surfaces step up from the canvas: panel, then hover, then selected.
    let steps = [
        dark.surface.canvas,
        dark.surface.panel,
        dark.surface.hover,
        dark.surface.selected,
    ]
    .map(luminance);
    assert!(steps.windows(2).all(|pair| pair[0] < pair[1]), "{steps:?}");
}

#[test]
fn the_ground_is_neutral_grey() {
    // Direction 0.3: black, white and neutral greys; colour is left to the
    // states and the one blue. A cast comes only from the user's tint.
    let themes = themes();
    for (mode, tokens) in [("dark", themes.dark.tokens), ("light", themes.light.tokens)] {
        for (name, color) in [
            ("app", tokens.surface.app),
            ("panel", tokens.surface.panel),
            ("fill", tokens.surface.fill),
            ("text", tokens.text.primary),
        ] {
            assert!(color.s < 0.01, "{mode} {name}: saturation {:.2}", color.s);
        }
    }
}

/// Hue distance on the colour wheel, 0 to 0.5.
fn hue_distance(a: Hsla, b: Hsla) -> f32 {
    let d = (a.h - b.h).abs();
    d.min(1. - d)
}

#[test]
fn amber_is_spent_on_waiting_alone() {
    let themes = themes();
    for (mode, t) in [("dark", themes.dark.tokens), ("light", themes.light.tokens)] {
        let amber = t.attention.solid;
        for (name, color) in [
            ("attention.text", t.attention.text),
            ("attention.border", t.attention.border),
            ("session.waiting.icon", t.session.waiting.icon),
            ("session.waiting.label_text", t.session.waiting.label_text),
        ] {
            assert!(
                hue_distance(color, amber) < 0.03,
                "{mode}: {name} is not amber"
            );
        }
        // 18 degrees apart at least: no other role can pass for amber.
        for (name, color) in [
            ("accent.solid", t.accent.solid),
            ("text.accent", t.text.accent),
            ("border.focus", t.border.focus),
            ("session.working.icon", t.session.working.icon),
            ("session.error.icon", t.session.error.icon),
            ("signal.success", t.signal.success),
            ("diff.added_text", t.diff.added_text),
            ("diff.removed_text", t.diff.removed_text),
            ("syntax.keyword", t.syntax.keyword),
            ("syntax.type", t.syntax.type_name),
            ("syntax.function", t.syntax.function),
            ("syntax.string", t.syntax.string),
            ("syntax.number", t.syntax.number),
        ] {
            assert!(
                hue_distance(color, amber) > 0.05,
                "{mode}: {name} is too close to amber"
            );
        }
        // Working is the cool accent hue.
        assert!(
            hue_distance(t.session.working.icon, t.accent.solid) < 0.03,
            "{mode}"
        );
    }
}

#[test]
fn a_system_accent_leaves_the_states_and_amber_alone() {
    let themes = themes();
    for (name, value) in ACCENTS {
        let accent: Hsla = gpui_kit::rgb(value).into();
        for base in [themes.dark.tokens, themes.light.tokens] {
            if let Ok(roles) = accent::derive(accent, &base) {
                let tokens = roles.apply(base);
                assert_eq!(tokens.attention, base.attention, "{name}");
                assert_eq!(tokens.session, base.session, "{name}");
            }
        }
    }
}

#[test]
fn only_light_floating_cards_cast_a_shadow_and_contrast_has_none() {
    let themes = themes();
    // A shadow does not show on black: the dark theme draws none.
    assert!(themes.dark.tokens.shadow.card().is_empty());
    assert_eq!(themes.light.tokens.shadow.card().len(), 2);
    for tokens in [themes.dark.tokens, themes.light.tokens] {
        assert!(tokens.shadow.composer().is_empty());
        assert_eq!(tokens.stroke.hairline, gpui_kit::px(1.));
        // Radii, smallest to largest.
        let r = tokens.radius;
        assert!(r.sm < r.icon && r.icon < r.md && r.md < r.row && r.row < r.lg);
        assert!(r.lg < r.card && r.card < r.xl);
    }
    for (name, palette) in contrast_palettes() {
        let tokens = match contrast::tokens(&palette) {
            Ok(tokens) => tokens,
            Err(error) => panic!("{name}: {error}"),
        };
        assert!(tokens.shadow.composer().is_empty(), "{name}");
        assert!(tokens.shadow.card().is_empty(), "{name}");
    }
}
