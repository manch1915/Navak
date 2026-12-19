//! Windows TLS server authentication with local chain information only.
use std::ptr::{null, null_mut};
use std::sync::Arc;
use windows_sys::Win32::Foundation::FILETIME;
use windows_sys::Win32::Security::Cryptography::*;

mod stores;
use stores::{Chain, Engine, Store};

/// Windows machine and user policies, or an explicitly isolated set of in-memory stores.
/// Guests cannot supply this value. Each policy must accept the chain and DNS name.
#[derive(Clone, Debug, Default)]
pub struct ServerTrust(Option<Arc<Isolated>>);

#[derive(Debug)]
struct Isolated {
    machine: Vec<Vec<u8>>,
    user: Vec<Vec<u8>>,
    disallowed: Vec<Vec<u8>>,
}

/// Received TLS peer material, with a DNS name already validated by rustls.
pub struct ServerPeer<'a> {
    /// DNS subject checked by the Windows SSL server policy.
    pub dns_name: &'a str,
    /// DER leaf of the received chain.
    pub leaf: &'a [u8],
    /// DER intermediates sent by the server.
    pub intermediates: &'a [&'a [u8]],
    /// Stapled OCSP response, if supplied by the server.
    pub ocsp: &'a [u8],
    /// TLS verification time, in seconds since the Unix epoch.
    pub unix_seconds: u64,
}

impl ServerTrust {
    /// Use the intersection of machine and current-user trust. A user-only CA
    /// cannot expand machine trust, and a user denial can narrow it.
    pub fn windows() -> Self {
        Self::default()
    }

    /// Select complete isolated in-memory policies. No user certificate store
    /// is opened. This permits testing the same platform policy and verifier.
    pub fn isolated(machine: Vec<Vec<u8>>, user: Vec<Vec<u8>>, disallowed: Vec<Vec<u8>>) -> Self {
        Self(Some(Arc::new(Isolated {
            machine,
            user,
            disallowed,
        })))
    }

    /// Verify the received chain, server identity, local distrust and available
    /// revocation evidence. A platform or policy lookup failure denies the peer.
    pub fn accepts(&self, peer: &ServerPeer<'_>) -> bool {
        self.verify(peer).is_some()
    }

    fn verify(&self, peer: &ServerPeer<'_>) -> Option<()> {
        if peer.dns_name.is_empty() || !peer.dns_name.is_ascii() || peer.dns_name.contains('\0') {
            return None;
        }
        let ticks = peer
            .unix_seconds
            .checked_add(11_644_473_600)?
            .checked_mul(10_000_000)?;
        let when = FILETIME {
            dwLowDateTime: ticks as u32,
            dwHighDateTime: (ticks >> 32) as u32,
        };
        let mut name: Vec<u16> = peer.dns_name.encode_utf16().chain(Some(0)).collect();
        let sent = Store::memory()?;
        let leaf = sent.add(peer.leaf)?;
        leaf.staple(peer.ocsp)?;
        for intermediate in peer.intermediates {
            sent.add(intermediate)?;
        }
        for machine in [true, false] {
            let location = if machine {
                CERT_SYSTEM_STORE_LOCAL_MACHINE
            } else {
                CERT_SYSTEM_STORE_CURRENT_USER
            };
            let roots;
            let denied;
            let engine = if let Some(fixture) = &self.0 {
                roots = Store::from_der(if machine {
                    &fixture.machine
                } else {
                    &fixture.user
                })?;
                denied = Store::from_der(&fixture.disallowed)?;
                Engine::new(true, Some(&roots))?
            } else {
                denied = Store::disallowed(location)?;
                Engine::new(machine, None)?
            };
            let chain = Chain::build(&engine, &sent, &leaf, &when)?;
            if !chain.ssl_and_distrust(&mut name, &denied) {
                return None;
            }
        }
        Some(())
    }
}

// Disable all chain-driven Internet retrieval, including AIA, automatic root
// updates and revocation URLs. Cached or stapled evidence remains applicable.
const OFFLINE: u32 = CERT_CHAIN_CACHE_ONLY_URL_RETRIEVAL
    | CERT_CHAIN_DISABLE_AUTH_ROOT_AUTO_UPDATE
    | CERT_CHAIN_DISABLE_AIA
    | CERT_CHAIN_REVOCATION_CHECK_CACHE_ONLY
    | CERT_CHAIN_REVOCATION_CHECK_CHAIN_EXCLUDE_ROOT
    | CERT_CHAIN_DISABLE_MY_PEER_TRUST
    | CERT_CHAIN_DISABLE_MD2_MD4;

impl Chain {
    fn build(engine: &Engine, sent: &Store, leaf: &stores::Cert, when: &FILETIME) -> Option<Self> {
        let mut purpose = szOID_PKIX_KP_SERVER_AUTH.cast_mut();
        let params = CERT_CHAIN_PARA {
            cbSize: size_of::<CERT_CHAIN_PARA>() as u32,
            RequestedUsage: CERT_USAGE_MATCH {
                dwType: USAGE_MATCH_TYPE_AND,
                Usage: CTL_USAGE {
                    cUsageIdentifier: 1,
                    rgpszUsageIdentifier: &mut purpose,
                },
            },
            ..Default::default()
        };
        let mut out = null_mut();
        // SAFETY: All input handles and nested pointers live through this call;
        // `out` is writable and a successful call transfers one chain reference.
        let ok = unsafe {
            CertGetCertificateChain(
                engine.0,
                leaf.0,
                when,
                sent.0,
                &params,
                OFFLINE,
                null(),
                &mut out,
            )
        };
        if ok == 0 || out.is_null() {
            return None;
        }
        Some(Self(out))
    }

    fn ssl_and_distrust(&self, name: &mut [u16], denied: &Store) -> bool {
        let mut ssl = HTTPSPolicyCallbackData {
            Anonymous: HTTPSPolicyCallbackData_0 {
                cbStruct: size_of::<HTTPSPolicyCallbackData>() as u32,
            },
            dwAuthType: AUTHTYPE_SERVER,
            fdwChecks: 0,
            pwszServerName: name.as_mut_ptr(),
        };
        let params = CERT_CHAIN_POLICY_PARA {
            cbSize: size_of::<CERT_CHAIN_POLICY_PARA>() as u32,
            // Match the platform TLS policy for unknown revocation status.
            // Explicit distrust, known revocations and all other errors still deny.
            dwFlags: CERT_CHAIN_POLICY_IGNORE_ALL_REV_UNKNOWN_FLAGS,
            pvExtraPolicyPara: (&raw mut ssl).cast(),
        };
        let mut status = CERT_CHAIN_POLICY_STATUS {
            cbSize: size_of::<CERT_CHAIN_POLICY_STATUS>() as u32,
            ..Default::default()
        };
        // SAFETY: The chain is live. All input, output and UTF-16 buffers stay
        // allocated for the call. Both the API and policy result are required.
        if unsafe {
            CertVerifyCertificateChainPolicy(CERT_CHAIN_POLICY_SSL, self.0, &params, &mut status)
        } == 0
            || status.dwError != 0
        {
            return false;
        }
        // SAFETY: Crypt32 owns these counted arrays for the lifetime of this
        // chain. No pointer escapes the borrow, and counts are bounded below.
        unsafe {
            let Some(context) = self.0.as_ref() else {
                return false;
            };
            if context.rgpChain.is_null() || !(1..=32).contains(&context.cChain) {
                return false;
            }
            for simple in std::slice::from_raw_parts(context.rgpChain, context.cChain as usize) {
                let Some(simple) = simple.as_ref() else {
                    return false;
                };
                if simple.rgpElement.is_null() || !(1..=64).contains(&simple.cElement) {
                    return false;
                }
                for element in
                    std::slice::from_raw_parts(simple.rgpElement, simple.cElement as usize)
                {
                    let Some(element) = element.as_ref() else {
                        return false;
                    };
                    if element.pCertContext.is_null() || !denied.permits(element.pCertContext) {
                        return false;
                    }
                }
            }
        }
        true
    }
}
