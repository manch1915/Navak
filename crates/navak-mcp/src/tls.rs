//! TLS for HTTP upstreams.
//!
//! rustls needs a process-wide crypto provider. The gateway uses `ring`, which builds with
//! the MSVC toolchain alone, instead of the default `aws-lc-rs`, which needs CMake and NASM.

use std::sync::Once;

/// Installs the `ring` provider as the process default, once. If something else already
/// installed a provider, that one stays.
pub(crate) fn ensure_provider() {
    static INSTALL: Once = Once::new();
    INSTALL.call_once(|| {
        let _ = rustls::crypto::ring::default_provider().install_default();
    });
}
