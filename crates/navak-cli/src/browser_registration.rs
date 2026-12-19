//! The shared Chromium manifest and the registrations that point to it.

pub(crate) mod install;

use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::ExitCode;

use anyhow::Context as _;
pub(crate) use navak_browser_host::installation::registration_path;
use navak_browser_host::manifest::Family;
#[cfg(test)]
use navak_browser_host::manifest::manifest_path;
use navak_browser_host::registry::Browser;
use navak_win::user_env::{DefaultRemoval, remove_matching_default_path_spellings};

#[cfg(test)]
pub(crate) fn fixture_spellings(path: &Path) -> (PathBuf, PathBuf) {
    // Change only the verbatim prefix: canonicalize also expands NTFS short names.
    let spelling = path.to_str().unwrap();
    let ordinary = spelling.strip_prefix(r"\\?\").unwrap_or(spelling);
    (
        PathBuf::from(ordinary),
        PathBuf::from(format!(r"\\?\{ordinary}")),
    )
}

pub(crate) fn manifest(family: Family) -> Option<PathBuf> {
    std::env::var_os("LOCALAPPDATA")
        .as_deref()
        .map(Path::new)
        .filter(|p| p.is_absolute())
        .map(|local| family.path(local))
}

pub(crate) fn keys() -> [(&'static str, String); 2] {
    Browser::ALL.map(|browser| {
        let name = match browser {
            Browser::Chrome => "Chrome",
            Browser::Edge => "Edge",
            Browser::Firefox => "Firefox",
        };
        (name, browser.key())
    })
}

pub(crate) fn selected_keys(family: Family) -> Vec<(&'static str, String)> {
    match family {
        Family::Chromium => keys().to_vec(),
        Family::Firefox => vec![("Firefox", Browser::Firefox.key())],
    }
}

pub(crate) fn uninstall(family: Family, json: bool) -> anyhow::Result<ExitCode> {
    let expected =
        manifest(family).context("LOCALAPPDATA does not identify the manifest directory")?;
    unregister(
        selected_keys(family),
        &expected,
        json,
        std::io::stdout().lock(),
    )
}

fn unregister(
    entries: impl IntoIterator<Item = (&'static str, String)>,
    expected: &Path,
    json: bool,
    mut out: impl Write,
) -> anyhow::Result<ExitCode> {
    #[derive(serde::Serialize)]
    struct Row {
        browser: &'static str,
        status: &'static str,
    }
    let (names, paths): (Vec<_>, Vec<_>) = entries.into_iter().unzip();
    let outcomes =
        remove_matching_default_path_spellings(&paths, &registration_path(expected), expected)
            .context("could not unregister browser hosts")?;
    let status = if outcomes.contains(&DefaultRemoval::KeptOther) {
        ExitCode::FAILURE
    } else {
        ExitCode::SUCCESS
    };
    let rows: Vec<_> = names
        .into_iter()
        .zip(outcomes)
        .map(|(browser, result)| Row {
            browser,
            status: match result {
                DefaultRemoval::Removed => "removed",
                DefaultRemoval::Missing => "missing",
                DefaultRemoval::KeptOther => "kept_other",
            },
        })
        .collect();
    if json {
        serde_json::to_writer_pretty(&mut out, &rows)?;
        writeln!(out)?;
    } else {
        for row in rows {
            writeln!(out, "{}  {}", row.browser, row.status)?;
        }
    }
    Ok(status)
}

#[cfg(test)]
mod tests {
    use super::*;
    use navak_win::user_env::{delete_user_key_tree, read_string_value, write_string_value};

    struct TestKey(String);

    impl Drop for TestKey {
        fn drop(&mut self) {
            let _ = delete_user_key_tree(&self.0);
        }
    }

    #[test]
    fn exact_legacy_and_standard_values_are_removed_without_the_manifest() -> anyhow::Result<()> {
        let dir = tempfile::tempdir()?;
        let key = TestKey(format!(
            r"Software\NavakTest\LegacyManifest-{}",
            dir.path().file_name().unwrap().to_string_lossy()
        ));
        let entries = keys().map(|(name, key_name)| (name, format!(r"{}\{key_name}", key.0)));
        let missing = dir.path().join("moved installation");
        let (standard, original) = fixture_spellings(&manifest_path(&missing));
        assert!(!missing.exists());
        write_string_value(&entries[0].1, "", original.to_str().unwrap(), 1)?;
        write_string_value(&entries[1].1, "", standard.to_str().unwrap(), 1)?;
        let mut text = Vec::new();
        assert_eq!(
            unregister(entries.clone(), &original, false, &mut text)?,
            ExitCode::SUCCESS
        );
        assert_eq!(text, b"Chrome  removed\nEdge  removed\n");
        for (_, key) in &entries {
            assert_eq!(read_string_value(key, "")?, None);
        }
        let other = original.to_str().unwrap().to_ascii_uppercase();
        write_string_value(&entries[0].1, "", &other, 1)?;
        write_string_value(&entries[1].1, "", original.to_str().unwrap(), 2)?;
        assert_eq!(
            unregister(entries.clone(), &original, true, Vec::new())?,
            ExitCode::FAILURE
        );
        assert_eq!(read_string_value(&entries[0].1, "")?, Some((other, 1)));
        assert_eq!(
            read_string_value(&entries[1].1, "")?,
            Some((original.to_str().unwrap().into(), 2))
        );
        Ok(())
    }

    #[test]
    fn uninstall_preserves_the_shared_file_and_foreign_registry_data() -> anyhow::Result<()> {
        let dir = tempfile::tempdir()?;
        let scratch = TestKey(format!(
            r"Software\NavakTest\BrowserUninstall-{}",
            dir.path().file_name().unwrap().to_string_lossy()
        ));
        let entries = keys().map(|(name, key)| (name, format!(r"{}\{key}", scratch.0)));
        let chrome = &entries[0].1;
        let edge = &entries[1].1;
        let nested = format!(r"{chrome}\Other");
        let path = manifest_path(dir.path());
        let expected = path.to_str().unwrap();
        std::fs::create_dir_all(path.parent().unwrap())?;
        std::fs::write(&path, b"shared manifest")?;
        write_string_value(chrome, "", expected, 1)?;
        write_string_value(chrome, "named", "untouched", 1)?;
        write_string_value(&nested, "", "untouched", 1)?;
        write_string_value(edge, "", expected, 2)?;
        let call = |expected_code| -> anyhow::Result<serde_json::Value> {
            let mut out = Vec::new();
            assert_eq!(
                unregister(entries.clone(), &path, true, &mut out)?,
                expected_code
            );
            Ok(serde_json::from_slice(&out)?)
        };
        assert_eq!(
            call(ExitCode::FAILURE)?,
            serde_json::json!([{"browser":"Chrome","status":"removed"},{"browser":"Edge","status":"kept_other"}])
        );
        assert_eq!(read_string_value(chrome, "")?, None);
        assert_eq!(read_string_value(edge, "")?, Some((expected.into(), 2)));
        assert_eq!(
            read_string_value(chrome, "named")?,
            Some(("untouched".into(), 1))
        );
        assert_eq!(
            read_string_value(&nested, "")?,
            Some(("untouched".into(), 1))
        );
        assert_eq!(std::fs::read(&path)?, b"shared manifest");

        let different_case = expected.to_ascii_uppercase();
        assert_ne!(different_case, expected);
        write_string_value(edge, "", &different_case, 1)?;
        assert_eq!(call(ExitCode::FAILURE)?[1]["status"], "kept_other");
        assert_eq!(read_string_value(edge, "")?, Some((different_case, 1)));
        let mut text = Vec::new();
        assert_eq!(
            unregister(entries.clone(), &path, false, &mut text)?,
            ExitCode::FAILURE
        );
        assert_eq!(
            std::str::from_utf8(&text)?,
            "Chrome  missing\nEdge  kept_other\n"
        );
        write_string_value(edge, "", "different.json", 1)?;
        assert_eq!(call(ExitCode::FAILURE)?[1]["status"], "kept_other");
        assert_eq!(
            read_string_value(edge, "")?,
            Some(("different.json".into(), 1))
        );
        std::fs::remove_file(&path)?;
        write_string_value(edge, "", expected, 1)?;
        assert_eq!(call(ExitCode::SUCCESS)?[1]["status"], "removed");
        assert_eq!(
            call(ExitCode::SUCCESS)?,
            serde_json::json!([{"browser":"Chrome","status":"missing"},{"browser":"Edge","status":"missing"}])
        );
        text.clear();
        assert_eq!(
            unregister(entries.clone(), &path, false, &mut text)?,
            ExitCode::SUCCESS
        );
        assert_eq!(
            std::str::from_utf8(&text)?,
            "Chrome  missing\nEdge  missing\n"
        );

        write_string_value(chrome, "", expected, 1)?;
        let mut invalid = entries.clone();
        invalid[1].1.push('\0');
        let mut out = Vec::new();
        assert!(unregister(invalid, &path, false, &mut out).is_err());
        assert!(out.is_empty());
        assert_eq!(read_string_value(chrome, "")?, Some((expected.into(), 1)));
        assert_eq!(call(ExitCode::SUCCESS)?[0]["status"], "removed");
        Ok(())
    }
}
