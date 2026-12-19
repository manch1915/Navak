// Windows resources of the Navak executables: icon, version information and
// manifest. One file `include!`d by the build scripts of `navak-cli`,
// `navak-engine` and `navak-app`, so the three executables cannot drift apart.
//
// The `.rc` script is written at build time (the version comes from
// `Cargo.toml`) and compiled by `embed-resource`, which calls the resource
// compiler of the Windows SDK (`rc.exe`) or `llvm-rc`. The window build
// needs that SDK anyway (GPUI compiles its shaders with `fxc.exe` and embeds
// its manifest the same way), so this adds no new tool; without one the build
// stops with a message saying what is missing.

use std::fmt::Write as _;
use std::path::{Path, PathBuf};

/// What goes into one executable.
struct Resources {
    /// Cargo name of the binary target (`[[bin]] name`).
    bin: &'static str,
    /// `FileDescription`: the name Task Manager shows for the process.
    description: &'static str,
    /// Whether to embed `navak.manifest`. `false` for the window: GPUI links
    /// its own manifest into every executable that uses it, and a second
    /// manifest resource with the same id fails the link.
    manifest: bool,
}

const PRODUCT: &str = "Navak";
/// The publisher is the owner's call; until then the product name stands in.
const COMPANY: &str = "Navak";
const COPYRIGHT: &str = "Copyright (C) 2026 Navak";

fn embed(resources: &Resources) -> Result<(), String> {
    let env = |name: &str| std::env::var(name).map_err(|err| format!("{name}: {err}"));
    let crate_dir = PathBuf::from(env("CARGO_MANIFEST_DIR")?);
    let assets = crate_dir.join("../../assets/windows");
    let icon = assets.join("navak.ico");
    let manifest = assets.join("navak.manifest");
    for path in [&icon, &manifest, &assets.join("resources.rs")] {
        println!("cargo:rerun-if-changed={}", path.display());
    }
    if env("CARGO_CFG_TARGET_OS")? != "windows" {
        return Ok(());
    }

    let version = env("CARGO_PKG_VERSION")?;
    let number = |name: &str| -> Result<u16, String> {
        env(name)?
            .parse()
            .map_err(|err| format!("{name} is not a 16-bit number: {err}"))
    };
    let (major, minor, patch) = (
        number("CARGO_PKG_VERSION_MAJOR")?,
        number("CARGO_PKG_VERSION_MINOR")?,
        number("CARGO_PKG_VERSION_PATCH")?,
    );

    let mut rc = String::new();
    let quote = |path: &Path| -> Result<String, String> {
        let full = path
            .canonicalize()
            .map_err(|err| format!("{}: {err}", path.display()))?;
        // `canonicalize` gives a `\\?\` path, which `rc.exe` does not take.
        let text = full.to_string_lossy();
        let text = text.strip_prefix(r"\\?\").unwrap_or(&text);
        Ok(format!("\"{}\"", text.replace('\\', "\\\\")))
    };
    let mut line = |text: String| {
        rc.push_str(&text);
        rc.push('\n');
    };
    // Icon id 1: Explorer shows the first icon group, and GPUI loads id 1
    // for the window's title bar and taskbar button.
    line(format!("1 ICON {}", quote(&icon)?));
    if resources.manifest {
        // 24 = RT_MANIFEST, 1 = the manifest the loader reads for an `.exe`.
        line(format!("1 24 {}", quote(&manifest)?));
    }
    // Numbers instead of `winver.h` names, so no SDK include path is needed:
    // VS_FFI_FILEFLAGSMASK, VOS_NT_WINDOWS32, VFT_APP.
    line("1 VERSIONINFO".to_owned());
    line(format!("FILEVERSION {major},{minor},{patch},0"));
    line(format!("PRODUCTVERSION {major},{minor},{patch},0"));
    line(
        "FILEFLAGSMASK 0x3F\nFILEFLAGS 0x0\nFILEOS 0x40004\nFILETYPE 0x1\nFILESUBTYPE 0x0"
            .to_owned(),
    );
    line("BEGIN\n BLOCK \"StringFileInfo\"\n BEGIN\n  BLOCK \"040904B0\"\n  BEGIN".to_owned());
    let exe = format!("{}.exe", resources.bin);
    for (key, value) in [
        ("CompanyName", COMPANY),
        ("FileDescription", resources.description),
        ("FileVersion", version.as_str()),
        ("InternalName", resources.bin),
        ("LegalCopyright", COPYRIGHT),
        ("OriginalFilename", exe.as_str()),
        ("ProductName", PRODUCT),
        ("ProductVersion", version.as_str()),
    ] {
        let mut entry = String::new();
        // Values are ours and plain ASCII; a quote would end the string early.
        let _ = write!(entry, "   VALUE \"{key}\", \"{}\"", value.replace('"', "'"));
        line(entry);
    }
    line("  END\n END\n BLOCK \"VarFileInfo\"\n BEGIN\n  VALUE \"Translation\", 0x409, 1200\n END\nEND".to_owned());

    let out_dir = PathBuf::from(env("OUT_DIR")?);
    let script = out_dir.join(format!("{}.rc", resources.bin));
    std::fs::write(&script, rc).map_err(|err| format!("{}: {err}", script.display()))?;
    embed_resource::compile_for(&script, [resources.bin], embed_resource::NONE)
        .manifest_required()
        .map_err(|err| {
            format!(
                "could not embed the Windows resources of {exe}: {err}. Install the Windows SDK \
                 (its rc.exe) or put llvm-rc on PATH."
            )
        })
}
