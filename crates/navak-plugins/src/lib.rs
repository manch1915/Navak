//! Plugins for Navak: signed packages, manifests, declarative panels and the runtime contract.
//!
//! The order a package goes through, and why:
//!
//! 1. [`verify_package`] reads only the fixed header of a `.navakplugin` file, then checks its
//!    minisign signature over the payload against the publishers the owner trusts
//!    ([`TrustedPublishers`]). A package from an unknown publisher, or with a bad signature,
//!    is refused before a single entry of the payload is decoded.
//! 2. The payload is decoded in memory under [`PackageLimits`] (count, sizes, safe relative
//!    paths; the format has no links at all), and `plugin.toml` is parsed and checked
//!    ([`Manifest`]). The manifest must name the publisher whose key signed the package.
//! 3. [`install_files`] writes the verified entries into a fresh folder and renames it into
//!    place, so nobody sees a half-written plugin.
//! 4. [`PluginRegistry`] keeps what is installed and whether it is on, through a
//!    [`PluginStore`]. A plugin is installed switched off: the owner turns it on after seeing
//!    what it asks for.
//!
//! Running a plugin goes through the [`PluginRuntime`] trait with hard [`RuntimeLimits`]
//! (64 MiB of memory, a time limit per call). [`Sandbox`] wraps an instance and checks
//! everything it returns against the manifest and the panel limits ([`PanelLimits`]). This
//! crate offers the optional `wasmtime-runtime` adapter. The `fake` module (feature `testing`)
//! provides a scripted runtime for tests.
//!
//! The plugin interface is described in WIT under `wit/` ([`WIT_FILES`]).

#![warn(missing_docs)]

pub mod http_fetch;
mod manifest;
pub mod outbox_propose;
mod package;
mod panel;
mod paths;
mod publishers;
mod registry;
mod runtime;
/// Private host protocol for reading the selected conversation.
pub mod session_feed;
pub mod session_send;
#[cfg(any(feature = "installed-storage", feature = "wasmtime-runtime"))]
mod storage_api;
#[cfg(any(feature = "installed-storage", feature = "wasmtime-runtime"))]
pub use storage_api::{
    PrivateStorage, STORAGE_FRAME_BYTES, StorageAnswer, StorageCall, StorageError,
};
#[cfg(feature = "installed-storage")]
pub mod storage;
mod unpack;
#[cfg(feature = "wasmtime-runtime")]
mod wasmtime_runtime;
#[cfg(feature = "wasmtime-runtime")]
pub use wasmtime_runtime::{InstalledChannels, WasmtimeRuntime};

#[cfg(any(test, feature = "testing"))]
pub mod fake;

pub use manifest::{
    API_VERSION, CommandDecl, MANIFEST_FILE, MANIFEST_FORMAT, MAX_MANIFEST_BYTES, Manifest,
    ManifestError, PanelDecl, Permissions, RequestedLimits, ToolCardDecl, WASM_FILE,
    parse_manifest,
};
pub use package::{
    MAGIC, PACKAGE_FORMAT, PackageEntry, PackageError, PackageLimits, VerifiedPackage,
    encode_payload, read_package_file, seal, verify_package,
};
pub use panel::{
    FieldNode, Node, PanelError, PanelLimits, PanelTree, RawNode, RawNodeKind, RawPanel,
};
pub use paths::check_relative_path;
pub use publishers::{PublisherError, PublisherId, TrustedPublisher, TrustedPublishers};
pub use registry::{
    FileStore, MemoryStore, PluginRecord, PluginRegistry, PluginStore, RegistryError, StoreError,
};
pub use runtime::{
    CallError, HARD_CALL_TIMEOUT, HARD_MEMORY_BYTES, LoadRequest, PluginInstance, PluginRuntime,
    RuntimeLimits, Sandbox, SandboxError, ToolCall,
};
pub use unpack::{UnpackError, install_files};

/// The WIT files of the plugin interface `navak:plugin`, as `(file name, text)`.
pub const WIT_FILES: [(&str, &str); 3] = [
    ("types.wit", include_str!("../wit/types.wit")),
    ("host.wit", include_str!("../wit/host.wit")),
    ("world.wit", include_str!("../wit/world.wit")),
];

#[cfg(test)]
mod wit_tests {
    use super::*;

    fn file(name: &str) -> &'static str {
        WIT_FILES
            .iter()
            .find(|(n, _)| *n == name)
            .map(|(_, text)| *text)
            .unwrap()
    }

    #[test]
    fn every_file_declares_the_package_at_the_crate_api_version() {
        let line = format!("package navak:plugin@{API_VERSION};");
        for (name, text) in WIT_FILES {
            assert!(
                text.lines().any(|l| l.trim() == line),
                "{name} lacks {line}"
            );
        }
    }

    #[test]
    fn the_world_links_nothing_from_wasi() {
        let world = file("world.wit");
        let imports: Vec<&str> = world
            .lines()
            .map(str::trim)
            .filter(|l| l.starts_with("import ") || l.starts_with("include "))
            .collect();
        assert_eq!(imports, ["import host;"]);
        for (name, text) in WIT_FILES {
            assert!(!text.contains("wasi:"), "{name} mentions wasi");
        }
    }

    #[test]
    fn node_kinds_match_the_panel_model() {
        let types = file("types.wit");
        let start = types.find("variant node-kind").unwrap();
        let body = &types[start..start + types[start..].find('}').unwrap()];
        let mut wit: Vec<String> = body
            .lines()
            .skip(1)
            .map(|l| l.trim().trim_end_matches(','))
            .filter(|l| !l.is_empty() && !l.starts_with("//"))
            .map(|l| {
                l.split('(')
                    .next()
                    .unwrap()
                    .trim_start_matches('%')
                    .to_owned()
            })
            .collect();
        wit.sort();
        let samples = [
            RawNodeKind::Text {
                text: String::new(),
            },
            RawNodeKind::Heading {
                text: String::new(),
            },
            RawNodeKind::List,
            RawNodeKind::Row,
            RawNodeKind::Button {
                action: String::new(),
                label: String::new(),
                payload: String::new(),
            },
            RawNodeKind::Field(FieldNode {
                id: String::new(),
                label: String::new(),
                value: String::new(),
                placeholder: None,
            }),
            RawNodeKind::Divider,
        ];
        let mut rust: Vec<String> = samples
            .iter()
            .map(|k| {
                serde_json::to_value(k).unwrap()["kind"]
                    .as_str()
                    .unwrap()
                    .to_owned()
            })
            .collect();
        rust.sort();
        assert_eq!(wit, rust);
    }

    #[test]
    fn each_permission_has_its_host_function() {
        let host = file("host.wit");
        let json = serde_json::to_value(Permissions::default()).unwrap();
        for permission in json.as_object().unwrap().keys() {
            assert!(
                host.contains(&format!("Permission `{permission}`")),
                "host.wit has no function for {permission}"
            );
        }
        let world = file("world.wit");
        for export in [
            "activate",
            "run-command",
            "render-panel",
            "on-action",
            "render-tool-card",
        ] {
            assert!(
                world.contains(&format!("export {export}: func")),
                "{export}"
            );
        }
    }
}
