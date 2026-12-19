//! Read-only diagnostics for the browser helper's per-user registration.

use navak_browser_host::manifest::Family;
use std::{io::Write, process::ExitCode};

#[derive(serde::Serialize)]
struct Registration {
    browser: &'static str,
    status: &'static str,
    detail: String,
}

impl Registration {
    fn new(browser: &'static str, status: &'static str, detail: impl Into<String>) -> Self {
        Self {
            browser,
            status,
            detail: detail.into(),
        }
    }
}

pub(crate) fn run(family: Family, json: bool) -> anyhow::Result<ExitCode> {
    if family == Family::Firefox {
        let row = firefox_registration();
        let healthy = row.status == "ready";
        return write_rows(&[row], healthy, json, std::io::stdout().lock());
    }
    write_report(chromium_registrations(), json, std::io::stdout().lock())
}

fn firefox_registration() -> Registration {
    let Some(path) = crate::browser_registration::manifest(Family::Firefox) else {
        return Registration::new(
            "Firefox",
            "broken",
            "LOCALAPPDATA does not identify the manifest directory",
        );
    };
    windows::inspect_family(
        "Firefox",
        &navak_browser_host::registry::Browser::Firefox.key(),
        &path,
        Family::Firefox,
    )
}

fn write_report(
    [chrome, edge]: [Registration; 2],
    json: bool,
    out: impl Write,
) -> anyhow::Result<ExitCode> {
    let healthy = chrome.status == "ready" && edge.status == "ready";
    let report = [
        chrome,
        edge,
        Registration::new(
            "Firefox",
            "not_checked",
            "run navak browser doctor --browser firefox",
        ),
    ];
    write_rows(&report, healthy, json, out)
}

fn write_rows(
    report: &[Registration],
    healthy: bool,
    json: bool,
    mut out: impl Write,
) -> anyhow::Result<ExitCode> {
    if json {
        serde_json::to_writer_pretty(&mut out, report)?;
        writeln!(out)?;
    } else {
        for row in report {
            writeln!(out, "{}  {}  {}", row.browser, row.status, row.detail)?;
        }
    }
    Ok(if healthy {
        ExitCode::SUCCESS
    } else {
        ExitCode::FAILURE
    })
}

#[cfg(not(windows))]
fn chromium_registrations() -> [Registration; 2] {
    ["Chrome", "Edge"].map(|browser| {
        Registration::new(
            browser,
            "unsupported",
            "Navak checks Windows native host registrations",
        )
    })
}

#[cfg(windows)]
fn chromium_registrations() -> [Registration; 2] {
    let expected = crate::browser_registration::manifest(Family::Chromium);
    crate::browser_registration::keys().map(|(name, key)| match &expected {
        Some(path) => windows::inspect(name, &key, path),
        None => Registration::new(
            name,
            "broken",
            "LOCALAPPDATA does not identify the manifest directory",
        ),
    })
}

#[cfg(windows)]
pub(crate) mod windows {
    use super::Registration;
    use navak_browser_host::installation::check_manifest;
    use navak_browser_host::manifest::Family;
    use navak_win::user_env::read_string_value;
    use std::path::Path;

    pub(super) fn inspect(browser: &'static str, key: &str, expected: &Path) -> Registration {
        inspect_family(browser, key, expected, Family::Chromium)
    }
    pub(super) fn inspect_family(
        browser: &'static str,
        key: &str,
        expected: &Path,
        family: Family,
    ) -> Registration {
        let broken = |detail: String| Registration::new(browser, "broken", detail);
        let registered = match read_string_value(key, "") {
            Ok(Some((path, 1))) => path,
            Ok(None) => {
                return Registration::new(
                    browser,
                    "missing",
                    format!(r"HKCU\{key} has no default value"),
                );
            }
            Ok(Some(_)) => return broken("the default registry value must be REG_SZ".into()),
            Err(err) => return broken(format!(r"cannot read REG_SZ at HKCU\{key}: {err}")),
        };
        let manifest = Path::new(&registered);
        let comparable = crate::browser_registration::registration_path(manifest);
        let expected = crate::browser_registration::registration_path(expected);
        if !manifest.is_absolute()
            || comparable.components().count() != expected.components().count()
            || !comparable
                .components()
                .zip(expected.components())
                .all(|(a, b)| a.as_os_str().eq_ignore_ascii_case(b.as_os_str()))
        {
            return broken(format!(
                "the default registry value must point to {}",
                expected.display()
            ));
        }
        match check_manifest(manifest, family) {
            Ok(exe) => {
                Registration::new(browser, "ready", format!("{} -> {exe}", manifest.display()))
            }
            Err(err) => broken(format!("{}: {err}", manifest.display())),
        }
    }
}

#[cfg(test)]
mod tests;
