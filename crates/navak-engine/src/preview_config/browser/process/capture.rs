//! A single frame from the engine's private, inherited helper pipe.
use base64::{Engine as _, engine::general_purpose::STANDARD};

use super::*;

pub(super) const MAX_PNG: usize = 2 * 1024 * 1024;
pub(super) const MAX_LINE: usize = MAX_PNG.div_ceil(3) * 4 + 128;
#[derive(PartialEq, Eq)]
pub(super) struct PrivatePng(pub(super) Vec<u8>);
impl std::fmt::Debug for PrivatePng {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("PrivatePng")
    }
}
impl<'de> serde::Deserialize<'de> for PrivatePng {
    fn deserialize<D: serde::Deserializer<'de>>(de: D) -> Result<Self, D::Error> {
        let text = std::borrow::Cow::<str>::deserialize(de)?;
        let invalid = || serde::de::Error::custom("invalid preview frame");
        if text.len() > MAX_PNG.div_ceil(3) * 4 {
            return Err(invalid());
        }
        let png = STANDARD.decode(text.as_bytes()).map_err(|_| invalid())?;
        if dimensions(&png).is_none() {
            return Err(invalid());
        }
        Ok(Self(png))
    }
}

pub(in crate::preview_config::browser) fn dimensions(png: &[u8]) -> Option<(u32, u32)> {
    if png.len() > MAX_PNG
        || png.len() < 33
        || png.get(..16)? != b"\x89PNG\r\n\x1a\n\x00\x00\x00\x0dIHDR"
    {
        return None;
    }
    let width = u32::from_be_bytes(png[16..20].try_into().ok()?);
    let height = u32::from_be_bytes(png[20..24].try_into().ok()?);
    ((1..=1920).contains(&width) && (1..=1200).contains(&height) && width * height <= 2_304_000)
        .then_some((width, height))
}

impl Helper {
    pub(in crate::preview_config::browser) async fn pin_document(
        &mut self,
        tab: u32,
        document: std::num::NonZeroU64,
    ) -> Result<bool, RpcError> {
        self.send(Frame::PinDocument { tab, document }).await?;
        match self.reply(IO_TIMEOUT).await? {
            Reply::DocumentPinned {
                tab: t,
                document: d,
            } if tab == t && document == d => Ok(true),
            Reply::Error { .. } => Ok(false),
            _ => Err(unavailable()),
        }
    }

    pub(in crate::preview_config::browser) async fn release_document(
        &mut self,
        tab: u32,
        document: std::num::NonZeroU64,
    ) -> Outcome {
        self.send(Frame::ReleaseDocument { tab, document }).await?;
        match self.reply(IO_TIMEOUT).await? {
            Reply::DocumentReleased {
                tab: t,
                document: d,
            } if tab == t && document == d => Ok(()),
            _ => Err(unavailable()),
        }
    }

    pub(in crate::preview_config::browser) async fn frame_document(
        &mut self,
        tab: u32,
    ) -> Result<Option<std::num::NonZeroU64>, RpcError> {
        self.send(Frame::Document { tab }).await?;
        match self.reply(IO_TIMEOUT).await? {
            Reply::FrameDocument {
                tab: seen,
                document,
            } if seen == tab => Ok(Some(document)),
            Reply::Error { .. } => Ok(None),
            _ => Err(unavailable()),
        }
    }

    pub(in crate::preview_config::browser) async fn capture(
        &mut self,
        tab: u32,
        document: std::num::NonZeroU64,
    ) -> Result<Option<Vec<u8>>, RpcError> {
        self.send(Frame::Capture { tab, document }).await?;
        let result = self
            .reply_with_limit(Duration::from_secs(8), MAX_LINE)
            .await;
        if self.partial_reply.is_empty() {
            self.partial_reply = Vec::new();
        }
        match result? {
            Reply::Frame {
                tab: seen,
                document: source,
                png,
            } if tab == seen && source == document => Ok(Some(png.0)),
            Reply::Error { .. } => Ok(None),
            _ => Err(unavailable()),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[tokio::test]
    async fn private_frame_requires_matching_format_and_a_bounded_png_without_debug_payload() {
        let mut bytes = b"\x89PNG\r\n\x1a\n\0\0\0\rIHDR".to_vec();
        bytes.extend(1920u32.to_be_bytes());
        bytes.extend(1200u32.to_be_bytes());
        bytes.resize(33, 0);
        let msg = |b: &[u8]| {
            format!(
                "{{\"op\":\"frame\",\"tab\":7,\"document\":3,\"png\":\"{}\"}}\n",
                STANDARD.encode(b)
            )
        };
        let valid = msg(&bytes);
        let reply = read_reply(&mut valid.as_bytes(), &mut Vec::new(), MAX_LINE)
            .await
            .unwrap();
        assert!(matches!(reply, Reply::Frame { tab: 7, .. }));
        assert!(!format!("{reply:?}").contains("iVBOR"));
        bytes[16..20].copy_from_slice(&1921u32.to_be_bytes());
        assert!(
            read_reply(&mut msg(&bytes).as_bytes(), &mut Vec::new(), MAX_LINE)
                .await
                .is_err()
        );
        let invalid = b"{\"op\":\"frame\",\"tab\":7,\"document\":3,\"png\":\"??\"}\n";
        assert!(
            read_reply(&mut invalid.as_slice(), &mut Vec::new(), MAX_LINE)
                .await
                .is_err()
        );
    }
}
