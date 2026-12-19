use super::{PushError, URL_SAFE_NO_PAD};
use base64::Engine as _;
use ring::{
    rand::SystemRandom,
    signature::{ECDSA_P256_SHA256_FIXED_SIGNING, EcdsaKeyPair, KeyPair as _},
};
use url::Url;

/// A subscription capability URL. Keep it in the credential store and out of logs.
pub struct PushEndpoint(Url);

impl PushEndpoint {
    /// Accept only HTTPS endpoints of the supported browser push services.
    ///
    /// # Errors
    /// Reject a missing target, an unrecognized origin, or an ambiguous URL.
    pub fn parse(text: &str) -> Result<Self, PushError> {
        if !text.starts_with("https://")
            || text.len() > 1600
            || !text.is_ascii()
            || text.bytes().any(|b| b <= 32 || b == 127 || b == b'\\')
        {
            return Err(PushError);
        }
        let url = Url::parse(text).map_err(|_| PushError)?;
        let host = url.domain().ok_or(PushError)?;
        let supported = host == "fcm.googleapis.com"
            || host == "updates.push.services.mozilla.com"
            || host.ends_with(".push.apple.com")
            || host.ends_with(".notify.windows.com")
            || host.ends_with(".push.services.mozilla.com");
        if url.scheme() != "https"
            || url.port().is_some()
            || !url.username().is_empty()
            || url.password().is_some()
            || url.fragment().is_some()
            || !supported
            || url.path() == "/"
        {
            return Err(PushError);
        }
        Ok(Self(url))
    }

    /// Exact delivery URL for the transport. This value is sensitive.
    pub fn delivery_url(&self) -> &str {
        self.0.as_str()
    }
}

/// A VAPID signing key independent from the ephemeral encryption keys.
pub struct ApplicationKey(EcdsaKeyPair);

impl ApplicationKey {
    /// Create PKCS#8 bytes for this installation's credential store.
    ///
    /// # Errors
    /// The system random generator was unavailable.
    pub fn generate() -> Result<ring::pkcs8::Document, PushError> {
        EcdsaKeyPair::generate_pkcs8(&ECDSA_P256_SHA256_FIXED_SIGNING, &SystemRandom::new())
            .map_err(|_| PushError)
    }

    /// Reopen this installation's signing key.
    ///
    /// # Errors
    /// The credential was damaged or the random generator was unavailable.
    pub fn open(bytes: &[u8]) -> Result<Self, PushError> {
        EcdsaKeyPair::from_pkcs8(
            &ECDSA_P256_SHA256_FIXED_SIGNING,
            bytes,
            &SystemRandom::new(),
        )
        .map(Self)
        .map_err(|_| PushError)
    }

    /// Public applicationServerKey used by PushManager.subscribe.
    pub fn public_key(&self) -> String {
        URL_SAFE_NO_PAD.encode(self.0.public_key().as_ref())
    }

    /// Build a one-hour ES256 VAPID authorization bound to the endpoint's origin.
    /// The HTTPS contact is the public address configured by this installation.
    ///
    /// # Errors
    /// The contact or timestamp was invalid or signing failed.
    pub fn authorization(
        &self,
        endpoint: &PushEndpoint,
        contact: &str,
        unix_seconds: u64,
    ) -> Result<String, PushError> {
        let subject = Url::parse(contact).map_err(|_| PushError)?;
        if subject.scheme() != "https" || subject.origin().ascii_serialization() != contact {
            return Err(PushError);
        }
        let claims = serde_json::json!({
            "aud":endpoint.0.origin().ascii_serialization(),
            "exp":unix_seconds.checked_add(3600).ok_or(PushError)?,
            "sub":contact,
        });
        let header = URL_SAFE_NO_PAD.encode(br#"{"typ":"JWT","alg":"ES256"}"#);
        let payload = URL_SAFE_NO_PAD.encode(serde_json::to_vec(&claims).map_err(|_| PushError)?);
        let signed = format!("{header}.{payload}");
        let signature = self
            .0
            .sign(&SystemRandom::new(), signed.as_bytes())
            .map_err(|_| PushError)?;
        Ok(format!(
            "vapid t={signed}.{}, k={}",
            URL_SAFE_NO_PAD.encode(signature),
            self.public_key()
        ))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use ring::signature::{ECDSA_P256_SHA256_FIXED, UnparsedPublicKey};

    #[test]
    fn authorization_names_only_the_push_origin_and_survives_reopening() {
        let bytes = ApplicationKey::generate().unwrap();
        let key = ApplicationKey::open(bytes.as_ref()).unwrap();
        let endpoint = PushEndpoint::parse("https://web.push.apple.com/test-subscription").unwrap();
        let value = key
            .authorization(&endpoint, "https://navak.example.test", 1500)
            .unwrap();
        let (token, public) = value
            .strip_prefix("vapid t=")
            .unwrap()
            .split_once(", k=")
            .unwrap();
        let (signed, signature) = token.rsplit_once('.').unwrap();
        assert_eq!(
            public,
            ApplicationKey::open(bytes.as_ref()).unwrap().public_key()
        );
        UnparsedPublicKey::new(
            &ECDSA_P256_SHA256_FIXED,
            URL_SAFE_NO_PAD.decode(public).unwrap(),
        )
        .verify(
            signed.as_bytes(),
            &URL_SAFE_NO_PAD.decode(signature).unwrap(),
        )
        .unwrap();
        let (header, payload) = signed.split_once('.').unwrap();
        let json = |encoded: &str| {
            serde_json::from_slice::<serde_json::Value>(&URL_SAFE_NO_PAD.decode(encoded).unwrap())
                .unwrap()
        };
        assert_eq!(json(header), serde_json::json!({"typ":"JWT","alg":"ES256"}));
        assert_eq!(
            json(payload),
            serde_json::json!({"aud":"https://web.push.apple.com","exp":5100,"sub":"https://navak.example.test"})
        );
        for uri in [
            "https://elsewhere.test/push",
            "http://web.push.apple.com/path",
            "https://example.test@web.push.apple.com/path",
            "https://web.push.apple.com:8443/path",
            "https://web.push.apple.com.example.test/path",
            "https://fcm.googleapis.com/",
            "https://fcm.googleapis.com/path#frag",
        ] {
            assert!(PushEndpoint::parse(uri).is_err());
        }
    }
}
