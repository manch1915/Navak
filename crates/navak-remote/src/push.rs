//! The fixed, content-free waiting notification and its Web Push encryption (RFC 8291).
//! Subscription credentials, session text and names must never appear in diagnostics.

use base64::{Engine as _, engine::general_purpose::URL_SAFE_NO_PAD};
use ring::{
    aead, agreement, hkdf,
    rand::{SecureRandom as _, SystemRandom},
};
mod vapid;
pub use vapid::{ApplicationKey, PushEndpoint};

/// The only plaintext the Navak push sender accepts.
pub const WAITING_NOTICE: &[u8] = br#"{"type":"waiting"}"#;

/// A push subscription carried an invalid key or encryption was unavailable.
#[derive(Debug, thiserror::Error)]
#[error("could not seal the waiting notification")]
pub struct PushError;

/// Public ECDH key and private authentication secret supplied by the browser's Push API.
pub struct BrowserKeys {
    receiver: [u8; 65],
    auth: [u8; 16],
}

fn decode<const N: usize>(encoded: &str) -> Result<[u8; N], PushError> {
    let mut value = [0u8; N];
    match URL_SAFE_NO_PAD.decode_slice(encoded, &mut value) {
        Ok(n) if n == N => Ok(value),
        _ => Err(PushError),
    }
}

impl BrowserKeys {
    /// Read the standard base64url p256dh and auth fields from the browser.
    ///
    /// # Errors
    /// Invalid lengths, encoding or public-point prefix. The ECDH operation also
    /// validates the complete P-256 point before a message can be produced.
    pub fn from_subscription(p256dh: &str, auth: &str) -> Result<Self, PushError> {
        let receiver = decode(p256dh)?;
        if receiver[0] != 4 {
            return Err(PushError);
        }
        Ok(Self {
            receiver,
            auth: decode(auth)?,
        })
    }

    /// Encrypt a waiting notice using a fresh P-256 ephemeral key and random salt.
    ///
    /// # Errors
    /// Invalid browser point, entropy failure or failure to derive/seal the record.
    pub fn seal_waiting(&self) -> Result<Vec<u8>, PushError> {
        let rng = SystemRandom::new();
        let secret = agreement::EphemeralPrivateKey::generate(&agreement::ECDH_P256, &rng)
            .map_err(|_| PushError)?;
        let public = secret.compute_public_key().map_err(|_| PushError)?;
        let sender = public.as_ref().try_into().map_err(|_| PushError)?;
        let mut salt = [0u8; 16];
        rng.fill(&mut salt).map_err(|_| PushError)?;
        let receiver = agreement::UnparsedPublicKey::new(&agreement::ECDH_P256, self.receiver);
        agreement::agree_ephemeral(secret, &receiver, |shared| {
            seal(
                &self.receiver,
                sender,
                &self.auth,
                shared,
                &salt,
                WAITING_NOTICE,
            )
        })
        .map_err(|_| PushError)?
    }
}

struct Size(usize);
impl hkdf::KeyType for Size {
    fn len(&self) -> usize {
        self.0
    }
}

fn expand<const N: usize>(prk: &hkdf::Prk, info: &[&[u8]]) -> Result<[u8; N], PushError> {
    let mut output = [0; N];
    prk.expand(info, Size(N))
        .map_err(|_| PushError)?
        .fill(&mut output)
        .map_err(|_| PushError)?;
    Ok(output)
}

fn seal(
    receiver: &[u8; 65],
    sender: &[u8; 65],
    auth: &[u8; 16],
    shared: &[u8],
    salt: &[u8; 16],
    data: &[u8],
) -> Result<Vec<u8>, PushError> {
    let combined = hkdf::Salt::new(hkdf::HKDF_SHA256, auth).extract(shared);
    let ikm = expand::<32>(&combined, &[b"WebPush: info\0", receiver, sender])?;
    let prk = hkdf::Salt::new(hkdf::HKDF_SHA256, salt).extract(&ikm);
    let key = expand::<16>(&prk, &[b"Content-Encoding: aes128gcm\0"])?;
    let nonce = expand::<12>(&prk, &[b"Content-Encoding: nonce\0"])?;
    let key = aead::UnboundKey::new(&aead::AES_128_GCM, &key).map_err(|_| PushError)?;
    let mut record = data.to_vec();
    record.push(2); // Final record delimiter, RFC 8188 section 2.
    aead::LessSafeKey::new(key)
        .seal_in_place_append_tag(
            aead::Nonce::assume_unique_for_key(nonce),
            aead::Aad::empty(),
            &mut record,
        )
        .map_err(|_| PushError)?;
    let mut body = Vec::with_capacity(86 + record.len());
    body.extend_from_slice(salt);
    body.extend_from_slice(&4096u32.to_be_bytes());
    body.push(65);
    body.extend_from_slice(sender);
    body.extend_from_slice(&record);
    Ok(body)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn matches_the_published_rfc8291_body() {
        // Public interoperability vector, RFC 8291 section 5 and appendix A.
        let receiver = decode("BCVxsr7N_eNgVRqvHtD0zTZsEc6-VV-JvLexhqUzORcxaOzi6-AYWXvTBHm4bjyPjs7Vd8pZGH6SRpkNtoIAiw4").unwrap();
        let sender = decode("BP4z9KsN6nGRTbVYI_c7VJSPQTBtkgcy27mlmlMoZIIgDll6e3vCYLocInmYWAmS6TlzAC8wEqKK6PBru3jl7A8").unwrap();
        let shared = decode::<32>("kyrL1jIIOHEzg3sM2ZWRHDRB62YACZhhSlknJ672kSs").unwrap();
        let body = seal(
            &receiver,
            &sender,
            &decode("BTBZMqHH6r4Tts7J_aSIgg").unwrap(),
            &shared,
            &decode("DGv6ra1nlYgDCS1FRnbzlw").unwrap(),
            b"When I grow up, I want to be a watermelon",
        )
        .unwrap();
        assert_eq!(
            URL_SAFE_NO_PAD.encode(body),
            concat!(
                "DGv6ra1nlYgDCS1FRnbzlwAAEABBBP4z9KsN6nGRTbVYI_c7VJSPQTBtkgcy27ml",
                "mlMoZIIgDll6e3vCYLocInmYWAmS6TlzAC8wEqKK6PBru3jl7A_yl95bQpu6cVPT",
                "pK4Mqgkf1CXztLVBSt2Ks3oZwbuwXPXLWyouBWLVWGNWQexSgSxsj_Qulcy4a-fN"
            )
        );
    }

    #[test]
    fn generates_distinct_records_for_one_browser_and_rejects_invalid_points() {
        let public = "BCVxsr7N_eNgVRqvHtD0zTZsEc6-VV-JvLexhqUzORcxaOzi6-AYWXvTBHm4bjyPjs7Vd8pZGH6SRpkNtoIAiw4";
        let auth = "BTBZMqHH6r4Tts7J_aSIgg";
        let keys = BrowserKeys::from_subscription(public, auth).unwrap();
        let first = keys.seal_waiting().unwrap();
        let next = keys.seal_waiting().unwrap();
        assert_ne!(first[..16], next[..16]);
        assert_ne!(first[21..86], next[21..86]);
        assert_eq!(&first[16..21], &[0, 0, 16, 0, 65]);
        assert_eq!(first.len(), 86 + WAITING_NOTICE.len() + 1 + 16);
        assert!(BrowserKeys::from_subscription(public, "invalid").is_err());
        let mut invalid = [0; 65];
        invalid[0] = 4;
        let keys = BrowserKeys::from_subscription(&URL_SAFE_NO_PAD.encode(invalid), auth).unwrap();
        assert!(keys.seal_waiting().is_err());
    }
}
