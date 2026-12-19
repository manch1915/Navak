//! Signed, read-only snapshots of a single preference between two owner-approved computers.

use crate::theme::{Colors, Stamped};
use crate::token::{hex, unhex};
use navak_core::appearance::{ThemeRecord, UiTheme, installation_uuid};
use ring::{
    rand::SystemRandom,
    signature::{self, Ed25519KeyPair, KeyPair as _},
};
use serde::{Deserialize, Serialize};
use sha2::{Digest as _, Sha256};

/// Version of the peer HTTPS protocol, independent of desktop IPC.
pub const VERSION: u8 = 1;
/// A separately approved link that can also share the typed accent and neutral tint.
pub const COLORS_VERSION: u8 = 2;
/// Upper bound on each peer card, request and response.
pub const MAX_BYTES: usize = 2048;
/// Public invitations expire in five minutes.
pub const OFFER_TTL: u64 = 5 * 60 * 1000;

/// A single local invitation. Its fresh public key identifies the offer.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Card {
    /// Peer wire version.
    pub v: u8,
    /// Exact owner-configured public HTTPS origin.
    pub origin: String,
    /// Canonical v4 installation UUID.
    pub installation: String,
    /// Ed25519 public key as lowercase hex.
    pub key: String,
    /// Time limit for local approval, in epoch milliseconds.
    pub expires_at: u64,
}

impl Card {
    /// Validates fields of a card. Its HTTPS origin is additionally checked by the listener.
    pub fn valid(&self) -> bool {
        matches!(self.v, VERSION | COLORS_VERSION)
            && installation_uuid(&self.installation).is_some()
            && fixed_hex(&self.key, 32)
            && self.key.bytes().any(|ch| ch != b'0')
            && !self.origin.is_empty()
            && self.origin.len() <= 270
    }
    /// True while the card may join a new link.
    pub fn open(&self, now: u64) -> bool {
        self.valid()
            && now < self.expires_at
            && self.expires_at <= now.saturating_add(OFFER_TTL * 2)
    }
    fn encode(&self, buf: &mut Vec<u8>) {
        buf.push(self.v);
        for s in [&self.installation, &self.origin, &self.key] {
            buf.extend_from_slice(&(s.len() as u64).to_be_bytes());
            buf.extend_from_slice(s.as_bytes());
        }
        buf.extend_from_slice(&self.expires_at.to_be_bytes());
    }
}

/// Symmetric comparison fingerprint. Changes to either identity, key, origin or deadline change it.
pub fn link_id(a: &Card, b: &Card) -> Option<String> {
    if !a.valid()
        || !b.valid()
        || a.v != b.v
        || a.installation == b.installation
        || a.origin == b.origin
        || a.key == b.key
    {
        return None;
    }
    let (first, second) = if a.installation < b.installation {
        (a, b)
    } else {
        (b, a)
    };
    let mut buf = if a.v == COLORS_VERSION {
        b"skiff/appearance-peer/link/v2\0".to_vec()
    } else {
        b"skiff/theme-peer/link/v1\0".to_vec()
    };
    first.encode(&mut buf);
    second.encode(&mut buf);
    Some(hex(&Sha256::digest(buf)))
}

fn fixed_hex(s: &str, bytes: usize) -> bool {
    s.len() == 2 * bytes
        && s.bytes()
            .all(|c| c.is_ascii_digit() || (b'a'..=b'f').contains(&c))
}

/// The request has no preference or setting payload.
#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Read {
    /// Peer protocol version.
    pub v: u8,
    /// Comparison fingerprint of this exact pair of cards.
    pub link: String,
    /// Positive, strictly increasing sequence for this direction.
    pub seq: i64,
    /// Ed25519 signature in lowercase hex.
    pub signature: String,
}

/// A reply signed by the publisher, including the request's link and sequence.
#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Snapshot {
    /// Peer protocol version.
    pub v: u8,
    /// Link fingerprint.
    pub link: String,
    /// Sequence of the request this answers.
    pub seq: i64,
    /// Saved preference, absent before a first choice.
    pub current: Option<ThemeRecord>,
    /// Present only on a link whose two invitations explicitly selected colours.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub colors: Option<Colors>,
    /// Publisher's signature over this envelope and projection.
    pub signature: String,
}

fn envelope(domain: &[u8], sender: &Card, receiver: &Card, link: &str, seq: i64) -> Vec<u8> {
    // Link (64 ASCII bytes) and both canonical UUIDs (36 each) have fixed lengths.
    let mut buf = domain.to_vec();
    buf.extend_from_slice(link.as_bytes());
    buf.extend_from_slice(sender.installation.as_bytes());
    buf.extend_from_slice(receiver.installation.as_bytes());
    buf.extend_from_slice(&seq.to_be_bytes());
    buf
}
fn request_bytes(sender: &Card, receiver: &Card, link: &str, seq: i64) -> Vec<u8> {
    let domain: &[u8] = if sender.v == COLORS_VERSION {
        b"skiff/appearance-peer/read/v2\0"
    } else {
        b"skiff/theme-peer/read/v1\0"
    };
    envelope(domain, sender, receiver, link, seq)
}
fn snapshot_bytes(
    sender: &Card,
    receiver: &Card,
    link: &str,
    seq: i64,
    current: Option<ThemeRecord>,
    colors: Option<Colors>,
) -> Vec<u8> {
    let domain: &[u8] = if sender.v == COLORS_VERSION {
        b"skiff/appearance-peer/snapshot/v2\0"
    } else {
        b"skiff/theme-peer/snapshot/v1\0"
    };
    let mut buf = envelope(domain, sender, receiver, link, seq);
    match current {
        None => buf.push(0),
        Some(record) => {
            buf.push(match record.theme {
                UiTheme::System => 1,
                UiTheme::Dark => 2,
                UiTheme::Light => 3,
            });
            buf.extend_from_slice(&record.stamp.wall.to_be_bytes());
            buf.extend_from_slice(&record.stamp.counter.to_be_bytes());
            buf.extend_from_slice(record.stamp.machine.as_bytes());
        }
    }
    if let Some(colors) = colors {
        append_color(&mut buf, colors.accent, |a| a as u8);
        append_color(&mut buf, colors.tint, |t| t as u8);
    }
    buf
}

fn append_color<T>(bytes: &mut Vec<u8>, value: Option<Stamped<T>>, tag: impl FnOnce(T) -> u8) {
    match value {
        None => bytes.push(0),
        Some(r) => {
            bytes.push(tag(r.value));
            bytes.extend_from_slice(&r.stamp.wall.to_be_bytes());
            bytes.extend_from_slice(&r.stamp.counter.to_be_bytes());
            bytes.extend_from_slice(r.stamp.machine.as_bytes());
        }
    }
}

/// A fresh per-offer private signing credential in PKCS#8; persist it only after local approval.
pub fn new_key() -> Option<Vec<u8>> {
    Some(
        Ed25519KeyPair::generate_pkcs8(&SystemRandom::new())
            .ok()?
            .as_ref()
            .to_vec(),
    )
}

/// A decoded credential for a single operation.
pub struct Signer(Ed25519KeyPair);
impl Signer {
    /// Load a private credential from Credential Manager or a pending offer.
    pub fn from_pkcs8(bytes: &[u8]) -> Option<Self> {
        Ed25519KeyPair::from_pkcs8(bytes).ok().map(Self)
    }
    /// Corresponding public key.
    pub fn public(&self) -> String {
        hex(self.0.public_key().as_ref())
    }
    /// Sign a read in one direction of the approved link.
    pub fn read(&self, sender: &Card, receiver: &Card, link: &str, seq: i64) -> Read {
        Read {
            v: sender.v,
            link: link.into(),
            seq,
            signature: hex(self
                .0
                .sign(&request_bytes(sender, receiver, link, seq))
                .as_ref()),
        }
    }
    /// Sign the projected reply, bound to this read's sequence.
    pub fn snapshot(
        &self,
        sender: &Card,
        receiver: &Card,
        read: &Read,
        current: Option<ThemeRecord>,
    ) -> Snapshot {
        self.sign_snapshot(sender, receiver, read, current, None)
    }

    /// Sign colours only for a matching pair of new, colour-enabled invitations.
    pub fn snapshot_colors(
        &self,
        sender: &Card,
        receiver: &Card,
        read: &Read,
        current: Option<ThemeRecord>,
        colors: Colors,
    ) -> Option<Snapshot> {
        if sender.v != COLORS_VERSION || receiver.v != COLORS_VERSION || read.v != COLORS_VERSION {
            return None;
        }
        Some(self.sign_snapshot(sender, receiver, read, current, Some(colors)))
    }

    fn sign_snapshot(
        &self,
        sender: &Card,
        receiver: &Card,
        read: &Read,
        current: Option<ThemeRecord>,
        colors: Option<Colors>,
    ) -> Snapshot {
        Snapshot {
            v: sender.v,
            link: read.link.clone(),
            seq: read.seq,
            current,
            colors,
            signature: hex(self
                .0
                .sign(&snapshot_bytes(
                    sender, receiver, &read.link, read.seq, current, colors,
                ))
                .as_ref()),
        }
    }
}
fn verify(key: &str, signature_hex: &str, bytes: &[u8]) -> bool {
    if !fixed_hex(signature_hex, 64) {
        return false;
    }
    let (Some(key), Some(sig)) = (unhex(key), unhex(signature_hex)) else {
        return false;
    };
    signature::UnparsedPublicKey::new(&signature::ED25519, key)
        .verify(bytes, &sig)
        .is_ok()
}
impl Read {
    /// Validate the request's exact version, link, direction and signature before consuming its sequence.
    pub fn verified(&self, sender: &Card, receiver: &Card, link: &str) -> bool {
        matches!(self.v, VERSION | COLORS_VERSION)
            && self.v == sender.v
            && self.v == receiver.v
            && self.seq > 0
            && self.link == link
            && verify(
                &sender.key,
                &self.signature,
                &request_bytes(sender, receiver, link, self.seq),
            )
    }
}
impl Snapshot {
    /// Verify a reply against one outstanding request in the reverse direction.
    pub fn verified(&self, sender: &Card, receiver: &Card, read: &Read) -> bool {
        matches!(self.v, VERSION | COLORS_VERSION)
            && self.v == sender.v
            && self.v == receiver.v
            && self.v == read.v
            && self.colors.is_some() == (self.v == COLORS_VERSION)
            && self.seq == read.seq
            && self.link == read.link
            && verify(
                &sender.key,
                &self.signature,
                &snapshot_bytes(
                    sender,
                    receiver,
                    &self.link,
                    self.seq,
                    self.current,
                    self.colors,
                ),
            )
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn signatures_bind_both_cards_direction_sequence_and_content() {
        let first = Signer::from_pkcs8(&new_key().unwrap()).unwrap();
        let second = Signer::from_pkcs8(&new_key().unwrap()).unwrap();
        let a = Card {
            v: 1,
            origin: "https://a.test".into(),
            installation: "11223344-5566-4788-99aa-bbccddeeff00".into(),
            key: first.public(),
            expires_at: 400,
        };
        let mut b = Card {
            origin: "https://b.test".into(),
            installation: "ff223344-5566-4788-99aa-bbccddeeff00".into(),
            key: second.public(),
            ..a
        };
        let link = link_id(&a, &b).unwrap();
        assert_eq!(link_id(&b, &a), Some(link.clone()));
        assert!(a.open(399));
        assert!(!a.open(400));
        let read = first.read(&a, &b, &link, 3);
        assert!(read.verified(&a, &b, &link));
        assert!(!read.verified(&b, &a, &link));
        let reply = second.snapshot(&b, &a, &read, None);
        assert!(reply.verified(&b, &a, &read));
        let other = first.read(&a, &b, &link, 4);
        assert!(!reply.verified(&b, &a, &other));
        b.origin = "https://changed.test".into();
        assert_ne!(link_id(&a, &b).unwrap(), link);
        b.installation = a.installation.clone();
        assert!(link_id(&a, &b).is_none());
    }

    #[test]
    fn colour_snapshots_bind_scope_both_stamps_and_each_value() {
        use crate::theme::{Accent, Tint};
        use navak_core::appearance::ThemeStamp;
        let signer = Signer::from_pkcs8(&new_key().unwrap()).unwrap();
        let remote = Signer::from_pkcs8(&new_key().unwrap()).unwrap();
        let a = Card {
            v: COLORS_VERSION,
            origin: "https://first.test".into(),
            installation: "11223344-5566-4788-99aa-bbccddeeff00".into(),
            key: signer.public(),
            expires_at: 500,
        };
        let b = Card {
            v: COLORS_VERSION,
            origin: "https://second.test".into(),
            installation: "ff223344-5566-4788-99aa-bbccddeeff00".into(),
            key: remote.public(),
            expires_at: 500,
        };
        let mut old_a = a.clone();
        old_a.v = VERSION;
        let mut old_b = b.clone();
        old_b.v = VERSION;
        let mut wrong_scope = remote.read(&old_b, &old_a, &link_id(&old_b, &old_a).unwrap(), 1);
        assert!(link_id(&a, &old_b).is_none());
        let link = link_id(&a, &b).unwrap();
        let read = remote.read(&b, &a, &link, 1);
        assert!(read.verified(&b, &a, &link));
        assert_ne!(wrong_scope.link, link);
        wrong_scope.link = link.clone();
        assert!(!wrong_scope.verified(&b, &a, &link));
        let stamp = ThemeStamp {
            wall: 17,
            counter: 2,
            machine: a.installation.parse().unwrap(),
        };
        let colors = Colors {
            accent: Some(Stamped {
                value: Accent::Iris,
                stamp,
            }),
            tint: Some(Stamped {
                value: Tint::Warm,
                stamp,
            }),
        };
        assert!(
            signer
                .snapshot_colors(&old_a, &old_b, &wrong_scope, None, colors)
                .is_none()
        );
        let old = signer.snapshot(&old_a, &old_b, &wrong_scope, None);
        assert!(serde_json::to_value(old).unwrap().get("colors").is_none());
        let snapshot = signer.snapshot_colors(&a, &b, &read, None, colors).unwrap();
        assert!(snapshot.verified(&a, &b, &read));
        assert!(!snapshot.verified(&a, &b, &wrong_scope));
        assert!(serde_json::to_vec(&snapshot).unwrap().len() < MAX_BYTES);
        let mut changed = snapshot.clone();
        changed
            .colors
            .as_mut()
            .unwrap()
            .accent
            .as_mut()
            .unwrap()
            .value = Accent::Rose;
        assert!(!changed.verified(&a, &b, &read));
        let mut changed = snapshot.clone();
        changed
            .colors
            .as_mut()
            .unwrap()
            .tint
            .as_mut()
            .unwrap()
            .stamp
            .counter += 1;
        assert!(!changed.verified(&a, &b, &read));
        let mut changed = snapshot.clone();
        changed.colors.as_mut().unwrap().tint = None;
        assert!(!changed.verified(&a, &b, &read));
        let mut changed = snapshot;
        changed.colors = None;
        assert!(!changed.verified(&a, &b, &read));
    }
}
