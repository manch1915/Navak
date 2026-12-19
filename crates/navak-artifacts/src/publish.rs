use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

use crate::{ArtifactError, ArtifactKind, Result};

/// Name of the outbox action a publish request becomes.
pub const PUBLISH_ACTION: &str = "artifact.publish";

/// Longest preview shown on the outbox card, in characters.
const PREVIEW_CHARS: usize = 400;
/// Most lines shown on the outbox card.
const PREVIEW_LINES: usize = 8;

/// Where a version would be uploaded. Credentials are never part of the target: the sender
/// takes them from the credential store when the owner approves.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "method", rename_all = "snake_case", deny_unknown_fields)]
pub enum PublishTarget {
    /// HTTP `PUT` of the file to a WebDAV address.
    WebdavPut {
        /// Full address of the file to create, `https://…` (plain `http` only for loopback).
        url: String,
    },
    /// Copy over SSH to the owner's server.
    Scp {
        /// `host` or `user@host`.
        host: String,
        /// Path on the server.
        remote_path: String,
    },
}

impl PublishTarget {
    /// Refuses targets that would carry credentials, reach somewhere unexpected or be read by a
    /// remote shell as more than a path.
    pub fn validate(&self) -> Result<()> {
        match self {
            Self::WebdavPut { url } => validate_url(url),
            Self::Scp { host, remote_path } => {
                validate_scp_host(host)?;
                validate_remote_path(remote_path)
            }
        }
    }

    /// Short human description for the outbox card.
    pub fn describe(&self) -> String {
        match self {
            Self::WebdavPut { url } => format!("PUT {url}"),
            Self::Scp { host, remote_path } => format!("scp {host}:{remote_path}"),
        }
    }
}

fn validate_url(url: &str) -> Result<()> {
    if url.len() > 2048
        || url
            .chars()
            .any(|c| c.is_whitespace() || c.is_control() || c == '\\')
    {
        return Err(ArtifactError::PublishTarget("invalid publishing address"));
    }
    let (_, rest) = url
        .split_once("://")
        .ok_or(ArtifactError::PublishTarget("address has no scheme"))?;
    let authority = rest.split(['/', '?', '#']).next().unwrap_or_default();
    if authority.is_empty() {
        return Err(ArtifactError::PublishTarget("address has no host"));
    }
    if authority.contains(['@', '%']) {
        return Err(ArtifactError::PublishTarget(
            "credentials in the address are not allowed",
        ));
    }
    let address = url::Url::parse(url)
        .map_err(|_| ArtifactError::PublishTarget("invalid publishing address"))?;
    if address.query().is_some() || address.fragment().is_some() {
        return Err(ArtifactError::PublishTarget(
            "use a publishing address without a query or fragment",
        ));
    }
    let local = match address.host() {
        Some(url::Host::Domain(name)) => name == "localhost",
        Some(url::Host::Ipv4(ip)) => ip.is_loopback(),
        Some(url::Host::Ipv6(ip)) => ip.is_loopback(),
        None => return Err(ArtifactError::PublishTarget("address has no host")),
    };
    match address.scheme() {
        "https" => Ok(()),
        "http" if local => Ok(()),
        "http" => Err(ArtifactError::PublishTarget(
            "plain http is allowed only for this computer",
        )),
        _ => Err(ArtifactError::PublishTarget(
            "only https addresses are allowed",
        )),
    }
}

fn validate_scp_host(host: &str) -> Result<()> {
    let (user, name) = match host.split_once('@') {
        Some((user, name)) => (Some(user), name),
        None => (None, host),
    };
    let plain = |s: &str| {
        !s.is_empty()
            && s.len() <= 253
            && !s.starts_with('-')
            && s.chars()
                .all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '-' | '_'))
    };
    if user.is_some_and(|u| !plain(u)) || !plain(name) {
        return Err(ArtifactError::PublishTarget(
            "server name has unexpected characters",
        ));
    }
    Ok(())
}

fn validate_remote_path(path: &str) -> Result<()> {
    // scp hands the remote path to the server's shell, so anything the shell interprets is out.
    let shell_free = path.chars().all(|c| {
        c.is_ascii_alphanumeric() || matches!(c, '/' | '.' | '-' | '_' | '~' | '+' | ',' | '=')
    });
    if path.is_empty() || path.len() > 1024 || !shell_free || path.starts_with('-') {
        return Err(ArtifactError::PublishTarget(
            "server path has unexpected characters",
        ));
    }
    if path.split('/').any(|part| part == "..") {
        return Err(ArtifactError::PublishTarget("'..' in the server path"));
    }
    Ok(())
}

/// A publication waiting in the outbox. It names what goes where and pins the exact bytes by
/// hash; it does not send anything and holds no credentials.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PublishRequest {
    /// Always [`PUBLISH_ACTION`].
    pub action: String,
    /// Artifact id.
    pub artifact_id: String,
    /// Version number being published.
    pub version: u32,
    /// Artifact title, for the card.
    pub title: String,
    /// Artifact kind.
    pub kind: ArtifactKind,
    /// Size of the content in bytes.
    pub size: u64,
    /// SHA-256 of the content, hex.
    pub sha256: String,
    /// Destination.
    pub target: PublishTarget,
    /// First lines of the content after the caller's redaction, for the card.
    pub preview: String,
}

/// The upload and the resulting link, shown together before the owner decides.
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PublicationReview {
    /// Immutable version, destination and masked content preview.
    pub publication: PublishRequest,
    /// Link to the file once the server accepts it.
    pub public_url: String,
}

impl PublishRequest {
    /// Builds a request for `content`; `redact` filters the preview (the engine passes its
    /// secret redactor so the card never shows a key that happens to be in the page).
    #[allow(clippy::too_many_arguments)]
    pub fn new(
        artifact_id: &str,
        version: u32,
        title: &str,
        kind: ArtifactKind,
        content: &[u8],
        target: PublishTarget,
        redact: &dyn Fn(&str) -> String,
    ) -> Result<Self> {
        target.validate()?;
        // The end of a displayed line or page can fall inside a known credential.
        let text = redact(&String::from_utf8_lossy(content));
        let mut preview: String = text
            .lines()
            .take(PREVIEW_LINES)
            .collect::<Vec<_>>()
            .join("\n");
        if preview.chars().count() > PREVIEW_CHARS {
            preview = preview.chars().take(PREVIEW_CHARS).collect();
            preview.push('…');
        }
        Ok(Self {
            action: PUBLISH_ACTION.to_owned(),
            artifact_id: artifact_id.to_owned(),
            version,
            title: redact(title),
            kind,
            size: content.len() as u64,
            sha256: format!("{:x}", Sha256::digest(content)),
            target,
            preview,
        })
    }

    /// The sender calls this right before uploading: the bytes it is about to send must be the
    /// bytes the owner approved.
    pub fn verify_content(&self, content: &[u8]) -> Result<()> {
        let actual = format!("{:x}", Sha256::digest(content));
        if actual == self.sha256 && content.len() as u64 == self.size {
            Ok(())
        } else {
            Err(ArtifactError::HashMismatch)
        }
    }

    /// JSON payload for the outbox entry.
    pub fn to_json(&self) -> Result<String> {
        serde_json::to_string(self).map_err(|e| ArtifactError::BadIndex(e.to_string()))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn same(s: &str) -> String {
        s.to_owned()
    }

    fn webdav(url: &str) -> PublishTarget {
        PublishTarget::WebdavPut { url: url.into() }
    }

    #[test]
    fn request_pins_hash_and_carries_no_credentials() {
        let content = b"<h1>Report</h1>\n<p>body</p>\n";
        let req = PublishRequest::new(
            "art-0123456789abcdef",
            2,
            "Report",
            ArtifactKind::Html,
            content,
            webdav("https://files.example.test/dav/report.html"),
            &same,
        )
        .unwrap();
        assert_eq!(req.action, "artifact.publish");
        assert_eq!(req.size, content.len() as u64);
        assert_eq!(req.sha256, format!("{:x}", Sha256::digest(content)));
        req.verify_content(content).unwrap();
        assert!(matches!(
            req.verify_content(b"<h1>Changed</h1>"),
            Err(ArtifactError::HashMismatch)
        ));
        let json = req.to_json().unwrap();
        assert!(!json.to_ascii_lowercase().contains("token"));
        assert!(!json.contains("password"));
        let back: PublishRequest = serde_json::from_str(&json).unwrap();
        assert_eq!(back, req);
    }

    #[test]
    fn preview_is_short_and_redacted() {
        let mut content = String::from("key=SECRETVALUE\n");
        for i in 0..50 {
            content.push_str(&format!("line {i}\n"));
        }
        let redact = |s: &str| s.replace("SECRETVALUE", "[hidden]");
        let req = PublishRequest::new(
            "art-0123456789abcdef",
            1,
            "t",
            ArtifactKind::Markdown,
            content.as_bytes(),
            webdav("https://h.example.test/x.md"),
            &redact,
        )
        .unwrap();
        assert!(!req.preview.contains("SECRETVALUE"));
        assert!(req.preview.contains("[hidden]"));
        assert_eq!(req.preview.lines().count(), PREVIEW_LINES);
    }

    #[test]
    fn publish_masks_the_title_and_complete_source_before_truncation() {
        let credential = "synthetic-credential";
        let content = format!("{}{credential}", ".".repeat(PREVIEW_CHARS - 5));
        let request = PublishRequest::new(
            "art-0123456789abcdef",
            1,
            credential,
            ArtifactKind::Markdown,
            content.as_bytes(),
            webdav("https://files.example.test/note.md"),
            &|text| text.replace(credential, "***"),
        )
        .unwrap();
        assert_eq!(request.title, "***");
        assert!(request.preview.ends_with("***"));
        assert!(!request.preview.contains("synth"));
        request.verify_content(content.as_bytes()).unwrap();
    }

    #[test]
    fn bad_targets_are_rejected() {
        for url in [
            "http://files.example.test/x",
            "http://127.example.test/x",
            "https://files.example.test/x?access=fixture",
            "https://files.example.test/x#fragment",
            "ftp://files.example.test/x",
            "https://user:pass@files.example.test/x",
            "https://files.example.test/a b",
            "https:///x",
            "files.example.test/x",
            "file:///C:/x",
        ] {
            assert!(webdav(url).validate().is_err(), "{url}");
        }
        for url in [
            "https://files.example.test/x",
            "http://127.0.0.1:8080/x",
            "http://localhost/x",
            "http://[::1]:9/x",
        ] {
            assert!(webdav(url).validate().is_ok(), "{url}");
        }
        let scp = |host: &str, path: &str| PublishTarget::Scp {
            host: host.into(),
            remote_path: path.into(),
        };
        assert!(
            scp("deploy@box.example.test", "/srv/www/a.html")
                .validate()
                .is_ok()
        );
        for (host, path) in [
            ("-oProxyCommand=x", "/srv/a"),
            ("box;rm", "/srv/a"),
            ("box", "/srv/$(id)"),
            ("box", "/srv/a b"),
            ("box", "/srv/../etc/passwd"),
            ("box", "-r"),
            ("box", ""),
        ] {
            assert!(scp(host, path).validate().is_err(), "{host} {path}");
        }
    }
}
