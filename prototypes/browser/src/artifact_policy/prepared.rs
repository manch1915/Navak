//! The installed renderer accepts a store label. Both roots belong to the process.
use std::fs::{File, OpenOptions};
use std::io::Read;
use std::os::windows::fs::{MetadataExt, OpenOptionsExt};
use std::path::{Component, Path, PathBuf, Prefix};

use anyhow::{Context, Result, ensure};
use windows::Win32::Storage::FileSystem::GetDriveTypeW;
use windows::core::HSTRING;

use super::{Document, Kind, policy};

pub fn load_installed_diagram(
    label: &str,
    sha256: &str,
    data: &Path,
    installation: &Path,
) -> Result<Document> {
    load_prepared(label, sha256, data, installation, |host, source| {
        ensure!(
            prepared_mermaid(host, source),
            "page is not a prepared Mermaid document"
        );
        Ok(Kind::Mermaid)
    })
}

/// Load one immutable prepared HTML or Markdown document for passive page capture.
pub fn load_installed_page(
    label: &str,
    sha256: &str,
    data: &Path,
    installation: &Path,
) -> Result<Document> {
    let mut doc = load_prepared(label, sha256, data, installation, prepared_page_kind)?;
    // Additional response policies intersect with the store's header and meta CSP.
    // Even inline handlers in stored HTML must stay inert during a page capture.
    doc.page.headers = HSTRING::from(format!(
        "{}\r\nContent-Security-Policy: script-src 'none'",
        doc.page.headers
    ));
    Ok(doc)
}

fn load_prepared(
    label: &str,
    sha256: &str,
    data: &Path,
    installation: &Path,
    select_kind: impl FnOnce(&str, &str) -> Result<Kind>,
) -> Result<Document> {
    use sha2::{Digest as _, Sha256};
    // Document::read checks the label before invoking the file reader.
    let index = data
        .join("artifacts/library-v1/render")
        .join(label)
        .join("index.html");
    Document::read(
        label,
        &index,
        &installation.join("artifact-lib"),
        bounded_file,
        |host, bytes| {
            ensure!(
                format!("{:x}", Sha256::digest(bytes)) == sha256,
                "prepared page changed"
            );
            select_kind(host, std::str::from_utf8(bytes)?)
        },
    )
}

fn prepared_prefix(host: &str, kind: Kind) -> String {
    format!(
        concat!(
            "<!DOCTYPE html>\n<html><head><meta http-equiv=\"Content-Security-Policy\" content=\"{}\">",
            "<meta charset=\"utf-8\"><meta name=\"referrer\" content=\"no-referrer\">"
        ),
        policy(host, kind)
    )
}

fn prepared_page_kind(host: &str, source: &str) -> Result<Kind> {
    if source
        .strip_prefix(&prepared_prefix(host, Kind::Html))
        .is_some_and(|s| s.starts_with('\n'))
    {
        return Ok(Kind::Html);
    }
    let markdown = "<link rel=\"stylesheet\" href=\"https://navak-lib.invalid/markdown.css\"></head><body class=\"markdown-body\">\n";
    ensure!(
        source
            .strip_prefix(&prepared_prefix(host, Kind::Markdown))
            .and_then(|s| s.strip_prefix(markdown))
            .and_then(|s| s.strip_suffix("</body></html>\n"))
            .is_some(),
        "page is not a prepared HTML or Markdown document"
    );
    Ok(Kind::Markdown)
}

fn prepared_mermaid(host: &str, source: &str) -> bool {
    let diagram = "<link rel=\"stylesheet\" href=\"https://navak-lib.invalid/mermaid.css\"></head><body><pre class=\"mermaid\">";
    let suffix = "</pre><script type=\"module\" src=\"https://navak-lib.invalid/mermaid-init.mjs\"></script></body></html>\n";
    source
        .strip_prefix(&prepared_prefix(host, Kind::Mermaid))
        .and_then(|s| s.strip_prefix(diagram))
        .and_then(|s| s.strip_suffix(suffix))
        .is_some_and(|text| !text.contains(['<', '>']))
}

fn bounded_file(path: &Path) -> Result<Vec<u8>> {
    let limit = match path.file_name().and_then(|n| n.to_str()) {
        Some("index.html") => 10 * 1024 * 1024 + 4096,
        Some("mermaid.min.js") => 6 * 1024 * 1024,
        Some("markdown.css" | "mermaid.css" | "mermaid-init.mjs") => 16 * 1024,
        _ => anyhow::bail!("unexpected artifact file"),
    };
    let mut parts = path.components();
    let Some(Component::Prefix(prefix)) = parts.next() else {
        anyhow::bail!("expected local drive")
    };
    ensure!(
        matches!(prefix.kind(), Prefix::Disk(_) | Prefix::VerbatimDisk(_))
            && parts.next() == Some(Component::RootDir),
        "expected absolute local drive"
    );
    let mut current = PathBuf::from(prefix.as_os_str());
    current.push(r"\");
    // SAFETY: terminated root string, before any file is opened. Exclude mapped network drives.
    let drive = unsafe { GetDriveTypeW(&HSTRING::from(current.as_os_str())) };
    ensure!(matches!(drive, 2 | 3 | 5 | 6), "expected local drive");
    // Holding each ancestor without write/delete sharing prevents substitution while descending.
    let mut held = Vec::<File>::new();
    let mut parts = parts.peekable();
    while let Some(part) = parts.next() {
        let Component::Normal(name) = part else {
            anyhow::bail!("unexpected path component")
        };
        current.push(name);
        let directory = parts.peek().is_some();
        let mut options = OpenOptions::new();
        if directory {
            options.access_mode(0x80); // FILE_READ_ATTRIBUTES
        } else {
            options.read(true);
        }
        let file = options
            .share_mode(1)
            .custom_flags(0x0020_0000 | 0x0200_0000)
            .open(&current)
            .with_context(|| format!("opening {}", current.display()))?;
        let meta = file.metadata()?;
        ensure!(meta.file_attributes() & 0x0400 == 0, "linked artifact path");
        if directory {
            ensure!(meta.is_dir(), "expected directory");
            held.push(file);
        } else {
            ensure!(
                meta.is_file() && meta.len() <= limit,
                "invalid artifact file size"
            );
            let mut bytes = Vec::with_capacity(usize::try_from(meta.len())?);
            file.take(limit + 1).read_to_end(&mut bytes)?;
            ensure!(bytes.len() as u64 <= limit, "artifact file exceeds limit");
            return Ok(bytes);
        }
    }
    None.context("missing artifact file")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn page_capture_identifies_the_exact_prepared_wrappers() {
        let host = "0123456789abcdef0123456789abcdef.navak-artifact.invalid";
        let html = format!("{}\n<p>Note</p>", prepared_prefix(host, Kind::Html));
        let md = format!(
            "{}<link rel=\"stylesheet\" href=\"https://navak-lib.invalid/markdown.css\"></head><body class=\"markdown-body\">\n<h1>Note</h1></body></html>\n",
            prepared_prefix(host, Kind::Markdown)
        );
        assert!(matches!(prepared_page_kind(host, &html), Ok(Kind::Html)));
        assert!(matches!(prepared_page_kind(host, &md), Ok(Kind::Markdown)));
        assert!(prepared_page_kind("other.invalid", &html).is_err());
        assert!(prepared_page_kind(host, &md.replace("markdown.css", "mermaid.css")).is_err());
        assert!(prepared_page_kind(host, &md.replace("</body></html>\n", "")).is_err());
        assert!(!prepared_mermaid(host, &md));
        let diagram = format!(
            "{}<link rel=\"stylesheet\" href=\"https://navak-lib.invalid/mermaid.css\"></head><body><pre class=\"mermaid\">graph TD</pre><script type=\"module\" src=\"https://navak-lib.invalid/mermaid-init.mjs\"></script></body></html>\n",
            prepared_prefix(host, Kind::Mermaid)
        );
        assert!(prepared_mermaid(host, &diagram));
        assert!(prepared_page_kind(host, &diagram).is_err());
    }
}
