//! Native test entry point used by the separate loopback TLS fixture.
use super::*;
use navak_win::credential;
use reqwest::{Certificate, ClientBuilder};
use std::{
    io::BufRead as _,
    process::ExitCode,
    sync::{
        OnceLock,
        atomic::{AtomicBool, Ordering},
    },
    time::Instant,
};

struct Scene {
    server: Server,
    certificate: Certificate,
    input_started: AtomicBool,
    cancel: bool,
    changed: bool,
    receipt: std::path::PathBuf,
    reported: AtomicBool,
    restore: bool,
    redirect: bool,
    passed: AtomicBool,
}
static SCENE: OnceLock<Scene> = OnceLock::new();

pub(super) fn fixture_tls(server: &Server, builder: ClientBuilder) -> ClientBuilder {
    if let Some(scene) = SCENE.get() {
        assert_eq!(server, &scene.server);
        return builder.tls_certs_only([scene.certificate.clone()]);
    }
    builder
}

pub(super) fn frame(view: &mut RemoteWindow, window: &mut Window, cx: &mut Context<RemoteWindow>) {
    let Some(scene) = SCENE.get() else { return };
    if view.active {
        return;
    }
    match &view.screen {
        Some(Err(Problem::PairFirst)) if !scene.restore => {
            if scene.input_started.swap(true, Ordering::SeqCst) {
                return;
            }
            println!("SERVER_INPUT ready");
            let field = view.code.clone();
            let read = cx.background_spawn(async {
                let mut line = String::new();
                std::io::stdin().lock().read_line(&mut line).unwrap();
                Secret::from(line.trim_end().to_owned())
            });
            window
                .spawn(cx, async move |cx| {
                    let code = read.await;
                    let _ = cx.update(|window, cx| {
                        field.update(cx, |input, cx| {
                            input.set_value(code.expose_str().unwrap(), window, cx);
                            input.focus(window, cx);
                        });
                        window.dispatch_keystroke(gpui_kit::Keystroke::parse("enter").unwrap(), cx);
                    });
                })
                .detach();
        }
        Some(Ok(Screen::Compare(p))) => {
            println!("SERVER_COMPARE {}", p.digits);
            if scene.cancel {
                scene.passed.store(true, Ordering::SeqCst);
            }
        }
        Some(Ok(Screen::Sessions(page))) => {
            println!("SERVER_PAGE {}", page.offset);
            if let Some(index) = view.rows.iter().position(|f| f.is_focused(window)) {
                println!(
                    "SERVER_ROW {} {}",
                    index,
                    view.scroll.logical_scroll_bottom().0
                );
                let scroll = view.scroll.clone();
                window.on_next_frame(move |_, _| {
                    println!(
                        "SERVER_VISIBLE {} {}",
                        index,
                        scroll.logical_scroll_bottom().0
                    )
                });
            }
            if page.offset != 0 {
                return;
            }
            assert!(
                page.items
                    .iter()
                    .any(|(name, _)| name == "TLS window fixture")
            );
            if !scene.reported.swap(true, Ordering::SeqCst) {
                if !scene.restore {
                    let (_, stamp) = credential::read_versioned(&scene.server.target())
                        .unwrap()
                        .unwrap();
                    std::fs::write(
                        &scene.receipt,
                        format!("{}\n{stamp}", scene.server.address()),
                    )
                    .unwrap();
                }
                accept_keys(window, cx);
                println!("SERVER_SESSIONS verified");
                if !scene.restore {
                    scene.passed.store(true, Ordering::SeqCst);
                }
            }
        }
        Some(Err(Problem::Revoked)) if scene.restore && scene.reported.load(Ordering::SeqCst) => {
            if !scene.passed.swap(true, Ordering::SeqCst) {
                println!("SERVER_REVOKED verified");
            }
        }
        Some(Err(Problem::Changed)) if scene.changed => {
            if !scene.passed.swap(true, Ordering::SeqCst) {
                println!("SERVER_CHANGED preserved");
            }
        }
        Some(Err(Problem::Redirect)) if scene.redirect => {
            if !scene.passed.swap(true, Ordering::SeqCst) {
                println!("SERVER_REDIRECT refused");
            }
        }
        Some(Err(p)) => {
            eprintln!("SERVER_ERROR {p:?}");
            cx.quit();
        }
        _ => {}
    }
}

// Dispatch the same key-down and key-up events as a native control, without
// activating the offscreen window or directing input at the user's desktop.
fn accept_keys(window: &Window, cx: &Context<RemoteWindow>) {
    let (send, mut receive) = tokio::sync::mpsc::unbounded_channel();
    std::thread::spawn(move || {
        for line in std::io::stdin().lock().lines().map_while(Result::ok) {
            let key = match line.as_str() {
                "tab" => "tab",
                "end" => "end",
                "enter" => "enter",
                _ => break,
            };
            if send.send(key).is_err() {
                break;
            }
        }
    });
    window
        .spawn(cx, async move |cx| {
            while let Some(line) = receive.recv().await {
                let key = gpui_kit::Keystroke::parse(line).unwrap();
                if cx
                    .update(|window, cx| {
                        let handled = window.dispatch_keystroke(key.clone(), cx);
                        println!(
                            "SERVER_KEY {line} handled={handled} focus={}",
                            window.focused(cx).is_some()
                        );
                        window.dispatch_event(
                            gpui_kit::PlatformInput::KeyUp(gpui_kit::KeyUpEvent { keystroke: key }),
                            cx,
                        );
                    })
                    .is_err()
                {
                    break;
                }
            }
        })
        .detach();
}

#[test]
#[ignore = "requires the isolated owner window, loopback HTTPS fixture and synthetic session"]
fn server_window_on_private_desktop() {
    assert_eq!(std::env::var("NAVAK_TEST_OFFSCREEN").as_deref(), Ok("1"));
    let address = std::env::var("NAVAK_TEST_SERVER").unwrap();
    let url = reqwest::Url::parse(&address).unwrap();
    assert_eq!(url.host_str(), Some("127.0.0.1"));
    assert!(url.port().is_some());
    let server = Server::parse(&address).unwrap();
    let cert = std::fs::read(std::env::var_os("NAVAK_TEST_SERVER_CA").unwrap()).unwrap();
    let stage = std::env::var("NAVAK_TEST_SERVER_STAGE").unwrap();
    let redirect = stage == "redirect";
    // A public marker cannot authenticate to any engine. The other test process
    // places it only in an empty, random fixture-origin slot and checks it verbatim.
    if stage == "cleanup" {
        if let Some(value) = credential::read(&server.target()).unwrap() {
            let text = value.expose_str().unwrap();
            let issued = std::env::var("NAVAK_TEST_SERVER_ISSUED_ID").unwrap_or_default();
            let mut fields = text.split('\n');
            let ours = (text == server.address()
                && std::env::var("NAVAK_TEST_SERVER_PLACED").as_deref() == Ok("1"))
                || (issued.len() == 32
                    && fields.next() == Some(server.address())
                    && fields.next() == Some(issued.as_str()));
            assert!(ours, "preserving an unrecognized binding");
            credential::delete(&server.target()).unwrap();
        }
        return;
    }
    if stage == "place-newer" {
        let marker = Secret::from(server.address().to_owned());
        assert!(credential::write_if_current(&server.target(), None, &marker, || true).unwrap());
        return;
    }
    if stage == "check-newer" {
        let stored = credential::read(&server.target()).unwrap().unwrap();
        assert!(
            stored.expose_str() == Some(server.address()),
            "the newer fixture binding changed"
        );
        credential::delete(&server.target()).unwrap();
        return;
    }
    if stage == "empty" {
        assert!(credential::read(&server.target()).unwrap().is_none());
        return;
    }
    assert!(matches!(
        stage.as_str(),
        "pair" | "cancel" | "changed" | "redirect" | "restore"
    ));
    let cancel = stage == "cancel";
    let restore = stage == "restore" || redirect;
    assert_eq!(
        credential::read(&server.target()).unwrap().is_some(),
        restore
    );
    let receipt = std::path::PathBuf::from(std::env::var_os("NAVAK_HOME").unwrap())
        .join("fixture-issued-version.txt");
    if restore {
        let (_, stamp) = credential::read_versioned(&server.target())
            .unwrap()
            .unwrap();
        assert_eq!(
            std::fs::read_to_string(&receipt).unwrap(),
            format!("{}\n{stamp}", server.address())
        );
    } else {
        assert!(!receipt.exists());
    }
    assert!(
        SCENE
            .set(Scene {
                server: server.clone(),
                certificate: Certificate::from_pem(&cert).unwrap(),
                input_started: AtomicBool::new(false),
                cancel,
                changed: stage == "changed",
                receipt: receipt.clone(),
                restore,
                redirect,
                reported: AtomicBool::new(false),
                passed: AtomicBool::new(false)
            })
            .is_ok()
    );
    let args = super::super::parse_args(
        [
            format!("--server={address}"),
            "--offscreen".into(),
            match std::env::var("NAVAK_TEST_SERVER_THEME").as_deref() {
                Ok("light") => "--theme=light".into(),
                _ => "--theme=dark".into(),
            },
        ]
        .into_iter(),
    )
    .unwrap();
    assert_eq!(super::super::run(args, Instant::now()), ExitCode::SUCCESS);
    if restore && !redirect {
        let (_, stamp) = credential::read_versioned(&server.target())
            .unwrap()
            .unwrap();
        assert_eq!(
            std::fs::read_to_string(&receipt).unwrap(),
            format!("{}\n{stamp}", server.address())
        );
        credential::delete(&server.target()).unwrap();
    }
    assert!(SCENE.get().unwrap().passed.load(Ordering::SeqCst));
}
