use super::*;
use crate::theme::{ActiveTokens as _, Density};
use gpui_kit::{
    AppContext as _, Context, IntoElement, Render, TestAppContext, Window, WindowOptions,
};
use navak_remote::{MachineId, theme::exchange};

struct View;

impl Render for View {
    fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        gpui_kit::div()
    }
}

#[gpui_kit::test]
fn an_open_window_honors_the_startup_override_and_applies_new_peer_choices_without_echo(
    cx: &mut TestAppContext,
) {
    let dir = tempfile::tempdir().unwrap();
    let path = path_in(dir.path());
    let machine = MachineId("11223344-5566-4788-99aa-bbccddeeff00".into());
    navak_remote::theme::edit(
        &path,
        LookEdit {
            theme: Some(UiTheme::Dark),
            accent: Some("rose"),
            tint: Some("warm"),
        },
        7,
    )
    .unwrap();
    let saved_bytes = std::fs::read(&path).unwrap();
    let (handle, _) = cx.update(|cx| {
        gpui_kit::init(cx);
        // Native notifications run on a Windows thread. This deterministic GPUI
        // scheduler receives the same Reload message from its own test thread.
        let edits = persist::start(path.clone(), cx, |_, _| Ok(()));
        bind_actions(
            Some(edits),
            Saved {
                theme: Some(ThemeChoice::Light),
                accent: Some(AccentChoice::Violet),
                tint: Some(Tint::Neutral),
            },
            cx,
        );
        gpui_kit::open_window(WindowOptions::default(), cx, |window, cx| {
            theme::install(
                theme::embedded_themes().unwrap(),
                ThemeChoice::Light,
                Density::default(),
                window.appearance(),
                cx,
            );
            theme::set_accent(AccentChoice::Violet, cx);
            theme::set_tint(Tint::Neutral, cx);
            cx.new(|_| View)
        })
        .unwrap()
    });
    cx.run_until_parked();
    cx.update(|cx| assert_eq!(cx.appearance().choice(), ThemeChoice::Light));
    assert_eq!(saved_bytes, std::fs::read(&path).unwrap());

    // Settings and palette dispatch this same action. The choice re-enables following.
    cx.update_window(handle, |_, window, cx| {
        window.dispatch_action(Box::new(ThemeSystem), cx)
    })
    .unwrap();
    cx.run_until_parked();
    assert_eq!(read(&path).theme, Some(ThemeChoice::System));
    cx.update(|cx| {
        apply_observed(
            0,
            Saved {
                theme: Some(ThemeChoice::Light),
                ..Default::default()
            },
            cx,
        );
        assert_eq!(cx.appearance().accent(), AccentChoice::Violet);
        assert_eq!(cx.appearance().tint(), Tint::Neutral);
        assert_eq!(cx.appearance().choice(), ThemeChoice::System);
    });
    let mut peer = exchange(
        &path,
        &machine,
        None,
        navak_remote::Clock::now(&navak_remote::SystemClock),
    )
    .unwrap()
    .unwrap();
    peer.stamp.counter += 1;
    peer.stamp.machine = "ff223344-5566-4788-99aa-bbccddeeff00".parse().unwrap();
    peer.theme = UiTheme::Dark;
    exchange(&path, &machine, Some(peer), peer.stamp.wall).unwrap();
    let imported = std::fs::read(&path).unwrap();
    assert_eq!(read(&path).theme, Some(ThemeChoice::Dark));
    cx.update(|cx| {
        cx.global::<Store>()
            .edits
            .as_ref()
            .unwrap()
            .send(persist::Request::Reload)
            .unwrap()
    });
    cx.run_until_parked();
    cx.update(|cx| assert_eq!(cx.appearance().choice(), ThemeChoice::Dark));
    assert_eq!(imported, std::fs::read(&path).unwrap());
    assert_eq!(
        exchange(&path, &machine, None, peer.stamp.wall).unwrap(),
        Some(peer)
    );

    // Release only the accent flag, then deliver an older observation.
    cx.update(|cx| {
        choose_accent(AccentChoice::Green, cx);
        apply_observed(
            1,
            Saved {
                accent: Some(AccentChoice::Rose),
                ..Default::default()
            },
            cx,
        );
        assert_eq!(cx.appearance().accent(), AccentChoice::Green);
    });
    cx.run_until_parked();
    cx.update(|cx| assert_eq!(cx.appearance().tint(), Tint::Neutral));

    // Reload a plain appearance file, including the legacy name of the iris accent.
    let replace = |cx: &mut TestAppContext, bytes: &[u8]| {
        std::fs::write(&path, bytes).unwrap();
        cx.update(|cx| {
            cx.global::<Store>()
                .edits
                .as_ref()
                .unwrap()
                .send(persist::Request::Reload)
                .unwrap()
        });
        cx.run_until_parked();
        assert_eq!(std::fs::read(&path).unwrap(), bytes);
    };
    replace(cx, br#"{"theme":"light","accent":"navak","tint":"warm"}"#);
    cx.update(|cx| {
        assert_eq!(cx.appearance().choice(), ThemeChoice::Light);
        assert_eq!(cx.appearance().accent(), AccentChoice::Navak);
        assert_eq!(cx.appearance().tint(), Tint::Neutral);
        choose_tint(Tint::Graphite, cx);
        apply_observed(
            2,
            Saved {
                tint: Some(Tint::Warm),
                ..Default::default()
            },
            cx,
        );
        assert_eq!(cx.appearance().tint(), Tint::Graphite);
    });
    cx.run_until_parked();
    replace(cx, br#"{"theme":"light","accent":"teal","tint":"warm"}"#);
    cx.update(|cx| {
        assert_eq!(cx.appearance().accent(), AccentChoice::Teal);
        assert_eq!(cx.appearance().tint(), Tint::Warm);
    });
}
