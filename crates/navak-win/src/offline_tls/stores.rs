use super::*;
use windows_sys::Win32::Foundation::{CRYPT_E_NOT_FOUND, ERROR_FILE_NOT_FOUND, GetLastError};

pub(super) struct Store(pub(super) HCERTSTORE);
pub(super) struct Cert(pub(super) *mut CERT_CONTEXT);
pub(super) struct Engine(pub(super) HCERTCHAINENGINE);
pub(super) struct Chain(pub(super) *mut CERT_CHAIN_CONTEXT);

impl Drop for Store {
    fn drop(&mut self) {
        // SAFETY: The handle owns one open store reference.
        unsafe {
            CertCloseStore(self.0, 0);
        }
    }
}
impl Drop for Cert {
    fn drop(&mut self) {
        // SAFETY: CertAdd/CertFind transferred one certificate reference.
        unsafe {
            CertFreeCertificateContext(self.0);
        }
    }
}
impl Drop for Engine {
    fn drop(&mut self) {
        // SAFETY: Every engine is owned and was created by CertCreateCertificateChainEngine.
        unsafe {
            CertFreeCertificateChainEngine(self.0);
        }
    }
}
impl Drop for Chain {
    fn drop(&mut self) {
        // SAFETY: CertGetCertificateChain transferred the chain reference.
        unsafe {
            CertFreeCertificateChain(self.0);
        }
    }
}

impl Store {
    pub(super) fn memory() -> Option<Self> {
        // SAFETY: The memory provider takes no provider data and returns an owned handle.
        let store = unsafe {
            CertOpenStore(
                CERT_STORE_PROV_MEMORY,
                0,
                0,
                CERT_STORE_DEFER_CLOSE_UNTIL_LAST_FREE_FLAG,
                null(),
            )
        };
        if store.is_null() {
            None
        } else {
            Some(Self(store))
        }
    }

    pub(super) fn from_der(certs: &[Vec<u8>]) -> Option<Self> {
        let store = Self::memory()?;
        for cert in certs {
            store.add(cert)?;
        }
        Some(store)
    }

    pub(super) fn disallowed(location: u32) -> Option<Self> {
        // SAFETY: A constant terminated store name and a read-only, existing
        // Windows system-store location are supplied. No store is created.
        let store = unsafe {
            CertOpenStore(
                CERT_STORE_PROV_SYSTEM_W,
                0,
                0,
                location | CERT_STORE_READONLY_FLAG | CERT_STORE_OPEN_EXISTING_FLAG,
                windows_sys::core::w!("Disallowed").cast(),
            )
        };
        if !store.is_null() {
            return Some(Self(store));
        }
        // SAFETY: Read the error from the immediately preceding CertOpenStore.
        let error = unsafe { GetLastError() };
        if error == ERROR_FILE_NOT_FOUND {
            Self::memory()
        } else {
            None
        }
    }

    pub(super) fn add(&self, der: &[u8]) -> Option<Cert> {
        let len = u32::try_from(der.len()).ok()?;
        let mut cert = null_mut();
        // SAFETY: The byte slice covers `len`; on success Crypt32 copies the
        // encoding and writes an owned, ref-counted context.
        let ok = unsafe {
            CertAddEncodedCertificateToStore(
                self.0,
                X509_ASN_ENCODING,
                der.as_ptr(),
                len,
                CERT_STORE_ADD_ALWAYS,
                &mut cert,
            )
        };
        if ok == 0 || cert.is_null() {
            return None;
        }
        Some(Cert(cert))
    }

    pub(super) fn permits(&self, cert: *const CERT_CONTEXT) -> bool {
        // SAFETY: The caller borrows a live certificate from the verified chain.
        // CERT_FIND_EXISTING compares certificate issuer and serial number.
        let found = unsafe {
            CertFindCertificateInStore(
                self.0,
                X509_ASN_ENCODING,
                0,
                CERT_FIND_EXISTING,
                cert.cast(),
                null(),
            )
        };
        if found.is_null() {
            // SAFETY: No intervening OS calls after CertFindCertificateInStore.
            return unsafe { GetLastError() } == CRYPT_E_NOT_FOUND as u32;
        }
        drop(Cert(found));
        false
    }
}

impl Cert {
    pub(super) fn staple(&self, ocsp: &[u8]) -> Option<()> {
        if ocsp.is_empty() {
            return Some(());
        }
        let data = CRYPT_INTEGER_BLOB {
            cbData: u32::try_from(ocsp.len()).ok()?,
            pbData: ocsp.as_ptr().cast_mut(),
        };
        // SAFETY: This is a memory-store leaf, the property data is a readable
        // CRYPT_DATA_BLOB, and no private or persistent store is modified.
        let ok = unsafe {
            CertSetCertificateContextProperty(
                self.0,
                CERT_OCSP_RESPONSE_PROP_ID,
                CERT_SET_PROPERTY_INHIBIT_PERSIST_FLAG,
                (&raw const data).cast(),
            )
        };
        (ok != 0).then_some(())
    }
}

impl Engine {
    pub(super) fn new(machine: bool, roots: Option<&Store>) -> Option<Self> {
        let config = CERT_CHAIN_ENGINE_CONFIG {
            cbSize: size_of::<CERT_CHAIN_ENGINE_CONFIG>() as u32,
            dwFlags: CERT_CHAIN_CACHE_ONLY_URL_RETRIEVAL
                | if machine {
                    CERT_CHAIN_USE_LOCAL_MACHINE_STORE
                } else {
                    0
                },
            hExclusiveRoot: roots.map_or(null_mut(), |store| store.0),
            ..Default::default()
        };
        let mut handle = null_mut();
        // SAFETY: The optional exclusive store remains live for engine use;
        // `handle` is writable and receives one owned reference on success.
        let ok = unsafe { CertCreateCertificateChainEngine(&config, &mut handle) };
        if ok == 0 || handle.is_null() {
            return None;
        }
        Some(Self(handle))
    }
}
