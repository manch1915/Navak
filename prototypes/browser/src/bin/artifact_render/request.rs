use anyhow::{Result, ensure};
use serde::{Deserialize, Deserializer};

use super::artifact_export::Format;

pub(super) const MAX_FRAME: u64 = 192;

#[derive(serde::Deserialize)]
#[serde(deny_unknown_fields)]
struct Identity {
    page: String,
    sha256: String,
}

#[derive(serde::Deserialize)]
#[serde(tag = "op", rename_all = "snake_case", deny_unknown_fields)]
enum Wire {
    Svg(Identity),
    Png(Identity),
    PagePng {
        page: String,
        sha256: String,
        index: u16,
        #[serde(default)]
        theme: Theme,
    },
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(super) enum Theme {
    #[default]
    System,
    Light,
    Dark,
}

impl<'de> Deserialize<'de> for Theme {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        match String::deserialize(deserializer)?.as_str() {
            "light" => Ok(Self::Light),
            "dark" => Ok(Self::Dark),
            other => Err(serde::de::Error::unknown_variant(other, &["light", "dark"])),
        }
    }
}

#[derive(Clone, Copy)]
pub(super) enum Operation {
    Diagram(Format),
    Page { index: u16, theme: Theme },
}

pub(super) struct Request {
    pub op: Operation,
    pub page: String,
    pub sha256: String,
}

pub(super) fn parse(bytes: &[u8]) -> Result<Request> {
    ensure!(bytes.len() as u64 <= MAX_FRAME, "oversized request");
    let wire: Wire =
        serde_json::from_slice(bytes).map_err(|_| anyhow::anyhow!("invalid export request"))?;
    let (op, Identity { page, sha256 }) = match wire {
        Wire::Svg(id) => (Operation::Diagram(Format::Svg), id),
        Wire::Png(id) => (Operation::Diagram(Format::Png), id),
        Wire::PagePng {
            page,
            sha256,
            index,
            theme,
        } => (Operation::Page { index, theme }, Identity { page, sha256 }),
    };
    let hex = |s: &str, size| {
        s.len() == size
            && s.bytes()
                .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
    };
    ensure!(
        hex(&page, 32) && hex(&sha256, 64),
        "invalid prepared page identity"
    );
    Ok(Request { op, page, sha256 })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn diagram_requests_require_a_store_label_and_digest() {
        let label = "a123456789abcdef0123456789abcdef";
        let hash = "a".repeat(64);
        for op in ["svg", "png"] {
            assert!(
                parse(format!(r#"{{"page":"{label}","op":"{op}","sha256":"{hash}"}}"#).as_bytes())
                    .is_ok()
            );
        }
        for bad in [
            format!(r#"{{"op":"svg","page":"{label}","sha256":"{hash}","op":"png"}}"#),
            format!(r#"{{"op":"png","page":"{label}","sha256":"{hash}","index":0}}"#),
            format!(r#"{{"op":"png","page":"{label}","sha256":"{hash}","theme":"dark"}}"#),
            format!(r#"{{"op":"svg","page":"{label}","op":"png"}}"#),
            format!(r#"{{"op":"svg","page":"{label}","path":"index.html"}}"#),
            format!(r#"{{"op":"navigate","page":"{label}"}}"#),
            format!(r#"{{"op":"svg","page":"../{label}"}}"#),
            format!(r#"{{"op":"svg","page":"{label}"}}{{}}"#),
            " ".repeat(193),
        ] {
            assert!(parse(bad.as_bytes()).is_err(), "{bad}");
        }
    }

    #[test]
    fn page_capture_requires_a_bounded_index_and_accepts_only_light_or_dark_if_specified() {
        let label = "1234567890abcdef1234567890abcdef";
        let hash = "f".repeat(64);
        let frame =
            |tail: &str| format!(r#"{{"op":"page_png","page":"{label}","sha256":"{hash}"{tail}}}"#);
        for index in [0, 1, u16::MAX] {
            let request = parse(frame(&format!(r#","index":{index}"#)).as_bytes()).unwrap();
            assert!(
                matches!(request.op, Operation::Page { index: value, theme: Theme::System } if value == index)
            );
        }
        for (name, expected) in [("light", Theme::Light), ("dark", Theme::Dark)] {
            let request =
                parse(frame(&format!(r#","index":5,"theme":"{name}""#)).as_bytes()).unwrap();
            assert!(matches!(request.op, Operation::Page { index: 5, theme } if theme == expected));
        }
        for tail in [
            "",
            r#","index":null"#,
            r#","index":65536"#,
            r#","index":-1"#,
            r#","index":"1""#,
            r#","index":0.5"#,
            r#","index":1,"index":0"#,
            r#","index":0,"url":"x""#,
            r#","index":0,"theme":"Dark""#,
            r#","index":0,"theme":"system""#,
            r#","index":0,"theme":null"#,
            r#","index":0,"theme":{"light":null}"#,
            r#","index":0,"theme":"light","theme":"dark""#,
        ] {
            assert!(parse(frame(tail).as_bytes()).is_err(), "{tail}");
        }
    }
}
