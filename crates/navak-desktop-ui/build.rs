//! Link the platform's native controls. The Windows application uses its existing GPUI window.
use std::env;

fn main() -> Result<(), Box<dyn std::error::Error>> {
    println!("cargo:rerun-if-changed=native");
    match env::var("CARGO_CFG_TARGET_OS")?.as_str() {
        "linux" => {
            let gtk = pkg_config::Config::new()
                .atleast_version("4.10")
                .cargo_metadata(false)
                .probe("gtk4")?;
            cc::Build::new()
                .file("native/linux.c")
                .includes(gtk.include_paths)
                .compile("navak_window");
            pkg_config::Config::new()
                .atleast_version("4.10")
                .probe("gtk4")?;
        }
        "macos" => {
            cc::Build::new()
                .file("native/macos.m")
                .flag("-fobjc-arc")
                .compile("navak_window");
            println!("cargo:rustc-link-lib=framework=AppKit");
            println!("cargo:rustc-link-lib=framework=Foundation");
        }
        _ => {}
    }
    Ok(())
}
