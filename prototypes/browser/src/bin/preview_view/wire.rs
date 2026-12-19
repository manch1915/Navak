use std::io::{self, BufRead, Read, Write};
use std::num::{NonZeroU32, NonZeroU64};
use std::path::PathBuf;
use std::sync::mpsc::{Receiver, sync_channel};

use anyhow::{Result, ensure};
use serde::{Deserialize, Serialize};
use url::{Host, Url};

#[derive(Clone, Copy, Debug, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Profile {
    Owner,
    Agent,
    #[serde(skip)]
    PrivateAgent,
}

impl Profile {
    pub fn name(self) -> &'static str {
        match self {
            Self::Owner => "owner",
            Self::Agent | Self::PrivateAgent => "agent",
        }
    }
}

#[path = "../../../../../crates/navak-browser-tools/src/viewport_preset.rs"]
mod viewport_preset;
pub use viewport_preset::ViewportPreset as Preset;

#[derive(Deserialize)]
#[serde(tag = "op", rename_all = "lowercase", deny_unknown_fields)]
pub enum Request {
    AgentOpen {},
    AgentDocument {},
    AgentAbort {},
    AgentClose {},
    AgentStep {
        document: NonZeroU64,
        step: crate::agent_wire::Step,
    },
    #[serde(rename = "capture_frame")]
    CaptureFrame {
        tab: NonZeroU64,
        document: NonZeroU64,
    },
    #[serde(rename = "pin_document")]
    PinDocument {
        tab: NonZeroU64,
        document: NonZeroU64,
    },
    #[serde(rename = "release_document")]
    ReleaseDocument {
        tab: NonZeroU64,
        document: NonZeroU64,
    },
    #[serde(rename = "frame_document")]
    FrameDocument {
        tab: NonZeroU64,
    },
    Open {
        parent_hwnd: u64,
        parent_pid: u32,
        origin: String,
        rect: [i32; 4],
        profile: Profile,
        udf: PathBuf,
    },
    Layout {
        rect: [i32; 4],
        visible: bool,
    },
    Reload {},
    Navread {},
    Navback {},
    Navforward {},
    Pickstart {
        tab: NonZeroU32,
        ticket: NonZeroU64,
    },
    Pickread {
        tab: NonZeroU32,
        ticket: NonZeroU64,
    },
    Pickcancel {
        tab: NonZeroU32,
        ticket: NonZeroU64,
    },
    Tabread {},
    Tabnew {},
    Tabselect {
        tab: u32,
    },
    Tabclose {
        tab: u32,
    },
    Visit {
        address: String,
    },
    Viewport {
        preset: Preset,
    },
    Ping {},
    Close {},
}

#[derive(Serialize)]
#[serde(tag = "op", rename_all = "lowercase")]
pub enum Reply {
    AgentAborted {},
    Agent {
        data: crate::agent_wire::Data,
    },
    Frame {
        tab: NonZeroU64,
        document: NonZeroU64,
        png: String,
    },
    #[serde(rename = "document_pinned")]
    DocumentPinned {
        tab: NonZeroU64,
        document: NonZeroU64,
    },
    #[serde(rename = "document_released")]
    DocumentReleased {
        tab: NonZeroU64,
        document: NonZeroU64,
    },
    #[serde(rename = "frame_document")]
    FrameDocument {
        tab: NonZeroU64,
        document: NonZeroU64,
    },
    Ready {
        browser_pid: u32,
        #[serde(skip_serializing_if = "Option::is_none")]
        agent_geometry_v1: Option<bool>,
        #[serde(skip_serializing_if = "Option::is_none")]
        agent_snapshot_v1: Option<bool>,
    },
    Applied,
    Navigation(Navigation),
    Picker {
        tab: NonZeroU32,
        ticket: NonZeroU64,
        #[serde(flatten)]
        result: PickState,
    },
    Tabs(Tabs),
    Pong,
    Closed,
    Error {
        code: &'static str,
    },
}

#[derive(Serialize)]
#[serde(tag = "state", rename_all = "lowercase")]
pub enum PickState {
    Pending,
    Cancelled,
    Picked { element: Element },
}

#[derive(Debug, Serialize)]
pub struct Element {
    pub tag: &'static str,
    pub selector: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub inner: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) details: Option<crate::details::Details>,
}

#[derive(Serialize)]
pub struct Tabs {
    pub active: u32,
    pub items: Vec<u32>,
    pub rejected: bool,
}

#[derive(Serialize)]
pub struct Navigation {
    pub address: Option<String>,
    pub can_back: bool,
    pub can_forward: bool,
    pub rejected: bool,
}

pub fn emit(reply: Reply) -> Result<()> {
    write_reply(&mut io::stdout().lock(), reply)
}

pub(super) fn write_reply(out: &mut impl Write, reply: Reply) -> Result<()> {
    serde_json::to_writer(&mut *out, &reply)?;
    out.write_all(b"\n")?;
    Ok(out.flush()?)
}

const MAX_LINE: usize = 16 * 1024;

pub fn reader(wake: impl Fn() + Send + 'static) -> Receiver<Result<Request, ()>> {
    let (tx, rx) = sync_channel(8);
    std::thread::spawn(move || {
        let mut input = io::stdin().lock();
        loop {
            let mut bytes = Vec::new();
            match input
                .by_ref()
                .take(MAX_LINE as u64 + 1)
                .read_until(b'\n', &mut bytes)
            {
                Ok(0) => break,
                Ok(n) if n <= MAX_LINE && bytes.last() == Some(&b'\n') => {
                    if let Ok(frame) = serde_json::from_slice(&bytes) {
                        if tx.send(Ok(frame)).is_err() {
                            break;
                        }
                        wake();
                        continue;
                    }
                }
                _ => {}
            }
            let _ = tx.send(Err(()));
            break;
        }
        drop(tx);
        wake();
    });
    rx
}

pub fn valid_rect([x, y, w, h]: [i32; 4]) -> bool {
    (0..=65_535).contains(&w)
        && (0..=65_535).contains(&h)
        && x.checked_add(w).is_some()
        && y.checked_add(h).is_some()
}

pub struct LocalOrigin(Url);

impl LocalOrigin {
    pub fn parse(raw: &str) -> Result<Self> {
        let url = Url::parse(raw)?;
        ensure!(
            matches!(url.scheme(), "http" | "https")
                && url.path() == "/"
                && url.query().is_none()
                && url.fragment().is_none(),
            "origin"
        );
        let local = match url.host() {
            Some(Host::Domain(host)) => {
                host == "localhost"
                    || host.strip_suffix(".localhost").is_some_and(|sub| {
                        sub.split('.').all(|label| {
                            !label.is_empty()
                                && label
                                    .bytes()
                                    .all(|c| c.is_ascii_alphanumeric() || c == b'-')
                        })
                    })
            }
            Some(Host::Ipv4(ip)) => ip == std::net::Ipv4Addr::LOCALHOST,
            Some(Host::Ipv6(ip)) => ip == std::net::Ipv6Addr::LOCALHOST,
            None => false,
        };
        let port = url.port_or_known_default().unwrap_or(0);
        let normal = url.origin().ascii_serialization();
        let explicit = format!("{}://{}:{port}", url.scheme(), url.host_str().unwrap_or(""));
        let input = raw.strip_suffix('/').unwrap_or(raw);
        // Require the literal local host spelling; URL normalization may erase credentials,
        // dot-segments, empty components or nonstandard numeric IPv4 spellings.
        ensure!(
            local
                && port != 0
                && (input.eq_ignore_ascii_case(&normal) || input.eq_ignore_ascii_case(&explicit)),
            "origin"
        );
        Ok(Self(url))
    }

    pub fn page(&self) -> &str {
        self.0.as_str()
    }

    pub fn allows(&self, candidate: &str) -> bool {
        Url::parse(candidate).is_ok_and(|url| {
            url.scheme() == self.0.scheme()
                && url.username().is_empty()
                && url.password().is_none()
                && url.origin() == self.0.origin()
        })
    }

    pub fn resolve_address(&self, address: &str) -> Option<Url> {
        if !valid_address(address) {
            return None;
        }
        let url = self.0.join(address).ok()?;
        (self.allows(url.as_str()) && valid_address(&url[url::Position::BeforePath..]))
            .then_some(url)
    }

    pub fn display_address(&self, source: &str) -> Option<String> {
        if !self.allows(source) {
            return None;
        }
        let url = Url::parse(source).ok()?;
        let address = &url[url::Position::BeforePath..];
        valid_address(address).then(|| address.to_owned())
    }

    pub fn network_options(&self) -> String {
        // Keep transports outside WebResourceRequested (including WebSockets) behind a
        // non-resolvable proxy. Only this exact HTTP(S) host and port bypass it.
        let direct = format!(
            "{}://{}:{}",
            self.0.scheme(),
            self.0.host_str().unwrap_or(""),
            self.0.port_or_known_default().unwrap_or(0)
        );
        format!(
            "--disable-background-networking --disable-component-update --disable-sync --disable-quic \
            --force-webrtc-ip-handling-policy=disable_non_proxied_udp --proxy-server=http://navak-preview.invalid:9 \
            --proxy-bypass-list=\"<-loopback>;{direct}\" --host-resolver-rules=\"MAP navak-preview.invalid ~NOTFOUND\""
        )
    }
}

fn valid_address(address: &str) -> bool {
    address.len() <= 2048
        && address.starts_with('/')
        && !address.starts_with("//")
        && !address.contains('\\')
        && !address.chars().any(char::is_control)
}

#[cfg(test)]
mod tests {
    #[test]
    fn capture_frame_binds_its_tab_and_document_before_reading_pixels() {
        use crate::FrameAction;
        let tab = std::num::NonZeroU64::new(9).unwrap();
        let document = std::num::NonZeroU64::new(4).unwrap();
        assert!(
            matches!(serde_json::from_str::<super::Request>(r#"{"op":"capture_frame","tab":9,"document":4}"#),Ok(super::Request::CaptureFrame{tab,document}) if tab.get()==9 && document.get()==4)
        );
        assert!(
            matches!(serde_json::from_str::<super::Request>(r#"{"op":"frame_document","tab":9}"#), Ok(super::Request::FrameDocument{tab}) if tab.get()==9)
        );
        for bad in [
            r#"{"op":"capture_frame","tab":0,"document":4}"#,
            r#"{"op":"capture_frame","tab":9,"document":0}"#,
            r#"{"op":"capture_frame","tab":9,"document":4,"url":"elsewhere"}"#,
            r#"{"op":"capture_frame","tab":9}"#,
            r#"{"op":"frame_document","tab":0}"#,
            r#"{"op":"frame_document","tab":9,"document":4}"#,
        ] {
            assert!(serde_json::from_str::<super::Request>(bad).is_err());
        }
        let no_image = || -> anyhow::Result<String> { panic!("unexpected pixel read") };
        let read = FrameAction::Document
            .reply(tab, document, no_image)
            .unwrap();
        assert_eq!(
            serde_json::to_value(read).unwrap(),
            serde_json::json!({"op":"frame_document","tab":9,"document":4})
        );
        let stale = std::num::NonZeroU64::new(3).unwrap();
        assert!(
            FrameAction::Capture(stale)
                .reply(tab, document, no_image)
                .is_err()
        );
        let reply = FrameAction::Capture(document)
            .reply(tab, document, || Ok("AA==".into()))
            .unwrap();
        assert_eq!(
            serde_json::to_value(reply).unwrap(),
            serde_json::json!({"op":"frame","tab":9,"document":4,"png":"AA=="})
        );
    }
    use super::*;
    use anyhow::Context as _;
    #[test]
    fn only_literal_local_origins_and_exact_subresource_origins() -> Result<()> {
        for s in [
            "http://127.0.0.1:81",
            "https://A.localhost:443/",
            "http://localhost/",
            "https://[::1]:8443",
        ] {
            let origin = LocalOrigin::parse(s)?;
            assert!(origin.allows(&format!("{}assets/main.js", origin.page())));
        }
        for s in [
            "http://127.1",
            "http://127.0.0.2",
            "http://:@localhost/",
            "https://localhost/x/..",
            "http://localhost:0",
            "http://a..localhost",
            "http://localhost?q",
            "https://localhost/#",
            "file:///",
        ] {
            assert!(LocalOrigin::parse(s).is_err(), "{s}");
        }
        let local = LocalOrigin::parse("http://app.localhost:3100/")?;
        for s in [
            "https://app.localhost:3100/a",
            "http://app.localhost:3101/a",
            "http://app.localhost.evil/a",
            "http://u:p@app.localhost:3100/a",
            "blob:http://app.localhost:3100/123",
            "file:///tmp/x",
            "edge://version/",
            "devtools://devtools/",
            "javascript:",
            "data:text/html,x",
        ] {
            assert!(!local.allows(s), "{s}");
        }
        Ok(())
    }

    #[test]
    fn manual_addresses_are_bounded_paths_on_the_approved_origin() -> Result<()> {
        let local = LocalOrigin::parse("http://127.0.0.1:5050/")?;
        for address in ["/", "/a?b=%23#c", "/one/../two", "/#"] {
            let url = local
                .resolve_address(address)
                .context("valid path refused")?;
            let display = local
                .display_address(url.as_str())
                .context("valid path hidden")?;
            assert!(local.resolve_address(&display) == Some(url));
        }
        for address in [
            "",
            "#part",
            "https://localhost",
            "//user@localhost/",
            "/a/..//other",
            "/a\\b",
            "/a\r\nb",
            "/\u{85}",
        ] {
            assert!(local.resolve_address(address).is_none());
        }
        assert!(
            local
                .resolve_address(&format!("/{}", "a".repeat(2047)))
                .is_some()
        );
        assert!(
            local
                .resolve_address(&format!("/{}", "a".repeat(2048)))
                .is_none()
        );
        assert!(
            local
                .display_address("http://127.0.0.1:5050//other")
                .is_none()
        );
        assert!(local.display_address("http://u@127.0.0.1:5050/").is_none());
        assert!(local.display_address("http://127.0.0.1:5051/").is_none());
        Ok(())
    }
    #[test]
    fn control_frames_have_no_extensible_command_or_input_fields() {
        for s in [
            r#"{"op":"ping","method":"test"}"#,
            r#"{"op":"layout","visible":true,"rect":[0,0,1,1],"url":"x"}"#,
            r#"{"op":"navigate","url":"x"}"#,
            r#"{"op":"close","op":"ping"}"#,
            r#"{"op":"reload","url":"http://127.0.0.1/"}"#,
            r#"{"op":"reload","method":"POST"}"#,
            r#"{"op":"navread","url":"/x"}"#,
            r#"{"op":"navforward","count":2}"#,
            r#"{"op":"tabnew","address":"/private"}"#,
            r#"{"op":"pickstart","tab":1,"ticket":0}"#,
            r#"{"op":"pickcancel","tab":0,"ticket":1}"#,
            r#"{"op":"pickread","ticket":1}"#,
            r#"{"op":"pickread","tab":1,"ticket":2,"nodeId":1}"#,
            r#"{"op":"tabselect","tab":4294967296}"#,
            r#"{"op":"tabclose","tab":-1}"#,
            r#"{"op":"visit","address":"/x","method":"POST"}"#,
            r#"{"op":"viewport","preset":"custom"}"#,
            r#"{"op":"viewport","preset":"phone","width":1}"#,
            r#"{"op":"viewport","preset":"tablet","touch":false}"#,
        ] {
            assert!(serde_json::from_str::<Request>(s).is_err(), "{s}");
        }
        assert!(valid_rect([16, 24, 640, 400]));
        assert!(!valid_rect([i32::MAX, 0, 1, 1]));
        assert!(!valid_rect([0, 0, -1, 1]));
    }

    #[test]
    fn owner_controls_accept_only_the_fixed_shapes() -> Result<()> {
        assert_eq!(
            serde_json::to_string(&Reply::Ready {
                browser_pid: 5,
                agent_geometry_v1: None,
                agent_snapshot_v1: None,
            })?,
            r#"{"op":"ready","browser_pid":5}"#
        );
        assert_eq!(
            serde_json::to_value(Reply::Ready {
                browser_pid: 5,
                agent_geometry_v1: Some(true),
                agent_snapshot_v1: None,
            })?["agent_geometry_v1"],
            true
        );
        assert!(matches!(
            serde_json::from_str::<Request>(r#"{"op":"reload"}"#)?,
            Request::Reload {}
        ));
        for (name, expected) in [
            ("responsive", Preset::Responsive),
            ("phone", Preset::Phone),
            ("tablet", Preset::Tablet),
        ] {
            let frame = format!(r#"{{"op":"viewport","preset":"{name}"}}"#);
            assert!(
                matches!(serde_json::from_str::<Request>(&frame)?, Request::Viewport { preset } if preset == expected)
            );
        }
        assert_eq!(
            serde_json::to_string(&Reply::Applied)?,
            r#"{"op":"applied"}"#
        );
        assert!(matches!(
            serde_json::from_str::<Request>(r#"{"op":"tabselect","tab":3}"#)?,
            Request::Tabselect { tab: 3 }
        ));
        assert_eq!(
            serde_json::to_value(Reply::Tabs(Tabs {
                active: 3,
                items: vec![2, 3],
                rejected: false
            }))?,
            serde_json::json!({"op":"tabs","active":3,"items":[2,3],"rejected":false}),
        );
        Ok(())
    }

    #[test]
    fn the_pipe_cannot_supply_a_picker_method_or_node() {
        for frame in [
            serde_json::json!({"op":"cdp","method":"DOM.disable"}),
            serde_json::json!({"op":"pickcancel","tab":1,"ticket":1,"method":"DOM.disable"}),
            serde_json::json!({"op":"pickread","tab":1,"ticket":1,"backendNodeIds":[1]}),
        ] {
            assert!(serde_json::from_value::<Request>(frame).is_err());
        }
    }
}
