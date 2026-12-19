//! What the pairing QR carries, and its modules for the window to draw.
//!
//! The link is `https://<address>/pair#c=<code>`: the code sits in the fragment, which the
//! browser never sends, so it does not reach proxy or tunnel logs.

use std::fmt;

use qrcode::{Color, EcLevel, QrCode};

use crate::pairing::PairingOffer;

/// The pairing link. `Debug` hides the code; [`Self::as_str`] is for the QR only.
#[derive(Clone, PartialEq, Eq)]
pub struct PairingLink(String);

/// Why a link could not be made.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum LinkError {
    /// The address is not `https://host[:port]` without path, query or fragment.
    #[error("the address must be https://host[:port] with nothing after it")]
    BadAddress,
    /// The text does not fit in a QR code.
    #[error("the link is too long for a QR code")]
    TooLong,
}

impl PairingLink {
    /// The link for `offer` at `base` (`https://machine.tailnet.ts.net` or with a port).
    /// Plain `http` is refused: the token cookie is `Secure`, so pairing over `http` would
    /// fail later anyway, and a QR must not invite it.
    pub fn new(base: &str, offer: &PairingOffer) -> Result<Self, LinkError> {
        let host = base
            .strip_prefix("https://")
            .ok_or(LinkError::BadAddress)?
            .trim_end_matches('/');
        let host_ok = !host.is_empty()
            && host.bytes().all(|b| {
                b.is_ascii_alphanumeric() || matches!(b, b'.' | b'-' | b':' | b'[' | b']')
            });
        if !host_ok {
            return Err(LinkError::BadAddress);
        }
        Ok(Self(format!("https://{host}/pair#c={}", offer.code)))
    }

    /// The text to encode.
    pub fn as_str(&self) -> &str {
        &self.0
    }

    /// The QR modules for this link.
    pub fn to_qr(&self) -> Result<QrMatrix, LinkError> {
        QrMatrix::encode(&self.0)
    }
}

impl fmt::Debug for PairingLink {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let shown = self.0.split('#').next().unwrap_or_default();
        write!(f, "PairingLink({shown}#..)")
    }
}

/// A QR code as a square of dark and light modules, row by row. The window draws a quiet
/// zone of four modules around it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct QrMatrix {
    width: usize,
    dark: Vec<bool>,
}

impl QrMatrix {
    /// Encode `text` with medium error correction (a phone screen photographed at an angle
    /// still reads; the link is short enough that the code stays small).
    pub fn encode(text: &str) -> Result<Self, LinkError> {
        let code = QrCode::with_error_correction_level(text.as_bytes(), EcLevel::M)
            .map_err(|_| LinkError::TooLong)?;
        Ok(Self {
            width: code.width(),
            dark: code
                .to_colors()
                .into_iter()
                .map(|c| c == Color::Dark)
                .collect(),
        })
    }

    /// Modules per side.
    pub fn width(&self) -> usize {
        self.width
    }

    /// Whether the module at column `x`, row `y` is dark; `false` outside.
    pub fn is_dark(&self, x: usize, y: usize) -> bool {
        x < self.width && y < self.width && self.dark[y * self.width + x]
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::pairing::PairingId;

    fn offer() -> PairingOffer {
        PairingOffer {
            id: PairingId::from_wire("p"),
            code: "00112233445566778899aabbccddeeff".into(),
            expires_at: 0,
        }
    }

    #[test]
    fn the_link_should_carry_the_code_in_the_fragment() {
        let link = PairingLink::new("https://box.example.ts.net/", &offer()).unwrap();
        assert_eq!(
            link.as_str(),
            "https://box.example.ts.net/pair#c=00112233445566778899aabbccddeeff"
        );
        assert!(!format!("{link:?}").contains("0011"));
        let with_port = PairingLink::new("https://127.0.0.1:8443", &offer()).unwrap();
        assert!(
            with_port
                .as_str()
                .starts_with("https://127.0.0.1:8443/pair#c=")
        );
    }

    #[test]
    fn only_a_bare_https_address_should_be_accepted() {
        for bad in [
            "http://box.example",
            "box.example",
            "https://",
            "https://box.example/path",
            "https://box.example?x=1",
            "https://user@box.example",
        ] {
            assert_eq!(
                PairingLink::new(bad, &offer()),
                Err(LinkError::BadAddress),
                "{bad}"
            );
        }
    }

    #[test]
    fn the_qr_should_have_finder_patterns() {
        let qr = PairingLink::new("https://box.example.ts.net", &offer())
            .unwrap()
            .to_qr()
            .unwrap();
        let w = qr.width();
        assert!(w >= 21 && (w - 17).is_multiple_of(4), "width {w}");
        // The 7x7 finder squares sit in three corners: dark outer ring, light ring, dark core.
        for (ox, oy) in [(0, 0), (w - 7, 0), (0, w - 7)] {
            assert!(qr.is_dark(ox, oy) && qr.is_dark(ox + 6, oy + 6));
            assert!(!qr.is_dark(ox + 1, oy + 1));
            assert!(qr.is_dark(ox + 3, oy + 3));
        }
        assert!(!qr.is_dark(w, 0));
    }
}
