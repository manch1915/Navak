use sha2::{Digest, Sha256};

use crate::{ArtifactError, ArtifactKind, Result, markdown_to_html};

/// Parent domain of every artifact host: `<label>.navak-artifact.invalid`.
///
/// `.invalid` is reserved and never resolves, so a host mapping mistake cannot reach the network.
pub const ARTIFACT_HOST_SUFFIX: &str = "navak-artifact.invalid";

/// Host of the shared library folder (Mermaid, theme styles), mapped by the browser helper.
pub const LIB_HOST: &str = "navak-lib.invalid";

/// Hex characters of the content hash used as the host label. A DNS label holds at most
/// 63 characters, so the full 64-character SHA-256 does not fit; 128 bits are plenty to keep
/// distinct pages on distinct origins.
const HOST_LABEL_LEN: usize = 32;
// Matches index.html in the installed renderer's bounded_file allowlist.
pub(crate) const MAX_DISPLAY_BYTES: usize = 10 * 1024 * 1024 + 4096;

/// A version prepared for display: the document and how it must be served.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RenderedPage {
    /// Virtual host the page is served from, unique to this rendered document.
    pub host: String,
    /// Full document, with the policy as the first element of `<head>`.
    pub html: String,
    /// Policy placed in the `<meta>` element.
    pub csp: String,
    /// Headers the helper sends with `index.html`; they repeat the policy so it holds even if
    /// the markup were ever parsed differently than expected.
    pub response_headers: Vec<(String, String)>,
}

impl RenderedPage {
    /// Address of the document on its virtual host.
    pub fn url(&self) -> String {
        format!("https://{}/index.html", self.host)
    }
}

/// Builds the policy for a page served from `own_host`.
///
/// Nothing is allowed by default; inline scripts and styles stay allowed because self-contained
/// pages need them, and the only hosts they may load from are the page's own host and, for kinds
/// that need it, the library host. `connect-src`, frames, forms, workers and `<base>` are closed.
/// `for_header` adds `frame-ancestors`, which a `<meta>` policy cannot carry.
pub fn content_security_policy(own_host: &str, with_lib: bool, for_header: bool) -> String {
    let mut hosts = format!("https://{own_host}");
    if with_lib {
        hosts.push_str(" https://");
        hosts.push_str(LIB_HOST);
    }
    let mut policy = format!(
        "default-src 'none'; script-src 'unsafe-inline' {hosts}; style-src 'unsafe-inline' {hosts}; \
         img-src data: blob: {hosts}; font-src data: {hosts}; media-src data: blob: {hosts}; \
         connect-src 'none'; frame-src 'none'; child-src 'none'; worker-src 'none'; \
         object-src 'none'; manifest-src 'none'; form-action 'none'; base-uri 'none'"
    );
    if for_header {
        policy.push_str("; frame-ancestors 'none'");
    }
    policy
}

/// Prepares one version of an artifact for display.
///
/// The document always starts with our own `<!DOCTYPE html><html><head>` and the policy `<meta>`
/// right after `<head>`. Whatever the artifact contains comes after it: a later `<html>` or
/// `<head>` tag is merged into ours by the HTML parser, a second policy can only narrow ours,
/// and no script can run before the policy is in force. Searching the artifact for its own
/// `<head>` would be fragile (comments, attributes, script strings), prepending is not.
pub fn render_page(kind: ArtifactKind, source: &str) -> RenderedPage {
    let (mut page, suffix, source) = page_frame(kind, source, usize::MAX);
    append_body(&mut page.html, kind, source);
    page.html.push_str(suffix);
    page
}

pub(crate) fn render_bounded(
    kind: ArtifactKind,
    source: &str,
    limit: usize,
) -> Result<RenderedPage> {
    let (mut page, suffix, source) = page_frame(kind, source, limit);
    let frame_size = page.html.len() + suffix.len();
    let body_size = match kind {
        ArtifactKind::Html => source.len(),
        ArtifactKind::Mermaid => source.bytes().fold(0usize, |size, c| {
            size.saturating_add(match c {
                b'&' => 5,
                b'<' | b'>' => 4,
                _ => 1,
            })
        }),
        // The writer measures the Markdown body as it serializes each fragment.
        ArtifactKind::Markdown => 0,
    };
    let size = frame_size.saturating_add(body_size);
    if size > limit {
        return Err(ArtifactError::TooLarge { size, limit });
    }
    if kind == ArtifactKind::Markdown {
        crate::markdown::append_bounded(&mut page.html, source, suffix.len(), limit)?;
    } else {
        append_body(&mut page.html, kind, source);
    }
    page.html.push_str(suffix);
    Ok(page)
}

fn append_body(html: &mut String, kind: ArtifactKind, source: &str) {
    match kind {
        ArtifactKind::Html => html.push_str(source),
        ArtifactKind::Markdown => html.push_str(&markdown_to_html(source)),
        ArtifactKind::Mermaid => html.push_str(&escape_text(source)),
    }
}

fn page_frame(
    kind: ArtifactKind,
    source: &str,
    capacity_limit: usize,
) -> (RenderedPage, &'static str, &str) {
    let host = host_for(kind, source);
    let with_lib = kind != ArtifactKind::Html;
    let csp = content_security_policy(&host, with_lib, false);
    let header_csp = content_security_policy(&host, with_lib, true);
    let source = source.strip_prefix('\u{feff}').unwrap_or(source);

    let mut html = String::with_capacity(source.len().saturating_add(1024).min(capacity_limit));
    html.push_str(
        "<!DOCTYPE html>\n<html><head><meta http-equiv=\"Content-Security-Policy\" content=\"",
    );
    html.push_str(&escape_attr(&csp));
    html.push_str("\"><meta charset=\"utf-8\"><meta name=\"referrer\" content=\"no-referrer\">");
    let suffix = match kind {
        ArtifactKind::Html => {
            html.push('\n');
            ""
        }
        ArtifactKind::Markdown => {
            html.push_str("<link rel=\"stylesheet\" href=\"https://");
            html.push_str(LIB_HOST);
            html.push_str("/markdown.css\"></head><body class=\"markdown-body\">\n");
            "</body></html>\n"
        }
        ArtifactKind::Mermaid => {
            html.push_str("<link rel=\"stylesheet\" href=\"https://");
            html.push_str(LIB_HOST);
            html.push_str("/mermaid.css\"></head><body><pre class=\"mermaid\">");
            "</pre><script type=\"module\" src=\"https://navak-lib.invalid/mermaid-init.mjs\"></script></body></html>\n"
        }
    };

    let response_headers = vec![
        ("Content-Security-Policy".to_owned(), header_csp),
        (
            "Content-Type".to_owned(),
            "text/html; charset=utf-8".to_owned(),
        ),
        ("X-Content-Type-Options".to_owned(), "nosniff".to_owned()),
        ("Referrer-Policy".to_owned(), "no-referrer".to_owned()),
        ("Cache-Control".to_owned(), "no-store".to_owned()),
    ];
    (
        RenderedPage {
            host,
            html,
            csp,
            response_headers,
        },
        suffix,
        source,
    )
}

/// Host derived from kind and content, so the same text shown as Markdown and as HTML lands on
/// different origins and a new version never shares storage with an old one.
fn host_for(kind: ArtifactKind, source: &str) -> String {
    let mut hasher = Sha256::new();
    hasher.update(kind.as_str().as_bytes());
    hasher.update([0u8]);
    hasher.update(source.as_bytes());
    let hex = format!("{:x}", hasher.finalize());
    format!("{}.{ARTIFACT_HOST_SUFFIX}", &hex[..HOST_LABEL_LEN])
}

fn escape_text(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    for c in text.chars() {
        match c {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            _ => out.push(c),
        }
    }
    out
}

fn escape_attr(text: &str) -> String {
    escape_text(text).replace('"', "&quot;")
}

#[cfg(test)]
mod tests {
    use super::*;

    const META_OPEN: &str = "<meta http-equiv=\"Content-Security-Policy\"";

    /// Byte offset of the first element start tag after `<head>` in the rendered page.
    fn first_element_after_head(html: &str) -> &str {
        let lower = html.to_ascii_lowercase();
        let head = lower
            .find("<head>")
            .map(|i| i + "<head>".len())
            .unwrap_or(0);
        &html[head..]
    }

    fn assert_policy_first(page: &RenderedPage) {
        assert!(
            page.html.starts_with("<!DOCTYPE html>\n<html><head>"),
            "page must open with our own head"
        );
        let after_head = first_element_after_head(&page.html);
        assert!(after_head.starts_with(META_OPEN), "{after_head}");
        // The first <meta>, <script>, <base> anywhere comes after (or is) our policy.
        let ours = page.html.find(META_OPEN).unwrap_or(usize::MAX);
        let lower = page.html.to_ascii_lowercase();
        for tag in ["<meta", "<script", "<base", "<link", "<style"] {
            if let Some(pos) = lower.find(tag) {
                assert!(pos >= ours, "{tag} at {pos} precedes the policy at {ours}");
            }
        }
        // The header repeats every directive of the meta policy and adds frame-ancestors.
        let header = page
            .response_headers
            .iter()
            .find(|(name, _)| name == "Content-Security-Policy")
            .map(|(_, value)| value.as_str())
            .unwrap_or_default();
        assert!(header.starts_with(&page.csp), "{header}");
        assert!(header.contains("frame-ancestors 'none'"));
        assert!(page.csp.starts_with("default-src 'none';"));
        assert!(page.csp.contains("connect-src 'none'"));
        assert!(page.csp.contains("base-uri 'none'"));
        assert!(page.csp.contains("form-action 'none'"));
    }

    #[test]
    fn script_cannot_lift_policy_it_comes_first_in_head_and_is_repeated_in_header() {
        let hostile = [
            // No <head> at all.
            "<p>hi</p><script>document.querySelector('meta').remove()</script>",
            // Its own permissive policy and a <base> pointing outside.
            "<html><head><meta http-equiv=\"Content-Security-Policy\" content=\"default-src *\"><base href=\"https://evil.example/\"></head><body></body></html>",
            // Script before any head, upper-case tags, a comment that looks like a head.
            "<script>fetch('https://evil.example')</script><!-- <head> --><HTML><HEAD><TITLE>x</TITLE></HEAD></HTML>",
            // Byte order mark and a doctype of its own.
            "\u{feff}<!doctype html><html lang=en><head><meta charset=latin1></head></html>",
            // Attempt to close our attribute from inside the content.
            "\"><meta http-equiv=\"Content-Security-Policy\" content=\"script-src *\">",
        ];
        for source in hostile {
            let page = render_page(ArtifactKind::Html, source);
            assert_policy_first(&page);
            assert!(!page.html.contains('\u{feff}'));
        }
    }

    #[test]
    fn html_policy_allows_only_its_own_host() {
        let page = render_page(ArtifactKind::Html, "<p>x</p>");
        assert!(page.host.ends_with(".navak-artifact.invalid"));
        let label = page.host.split('.').next().unwrap_or_default();
        assert_eq!(label.len(), 32);
        assert!(label.len() <= 63);
        assert!(page.csp.contains(&format!("https://{}", page.host)));
        assert!(!page.csp.contains(LIB_HOST));
        // No wildcard or scheme-wide source sneaks in.
        assert!(!page.csp.contains('*'));
        assert!(!page.csp.contains("https:;"));
        assert!(!page.csp.contains("https: "));
        assert_eq!(page.url(), format!("https://{}/index.html", page.host));
    }

    #[test]
    fn markdown_and_mermaid_pages_get_the_library_host_and_escape_content() {
        let md = render_page(ArtifactKind::Markdown, "# T\n<script>alert(1)</script>\n");
        assert_policy_first(&md);
        assert!(md.csp.contains(LIB_HOST));
        assert!(!md.html.contains("<script>alert"));

        let mmd = render_page(
            ArtifactKind::Mermaid,
            "graph TD\nA-->B\nB--></pre><script>alert(1)</script>",
        );
        assert_policy_first(&mmd);
        assert!(!mmd.html.contains("<script>alert"));
        assert!(mmd.html.contains("A--&gt;B"));
        assert!(
            mmd.html
                .contains("https://navak-lib.invalid/mermaid-init.mjs")
        );
    }

    #[test]
    fn host_depends_on_kind_and_content() {
        let a = render_page(ArtifactKind::Html, "x");
        let b = render_page(ArtifactKind::Markdown, "x");
        let c = render_page(ArtifactKind::Html, "y");
        let a2 = render_page(ArtifactKind::Html, "x");
        assert_ne!(a.host, b.host);
        assert_ne!(a.host, c.host);
        assert_eq!(a.host, a2.host);
    }

    #[test]
    fn cached_document_budget_includes_the_wrapper_and_preserves_exact_rendered_bytes() {
        for (kind, source) in [
            (ArtifactKind::Html, "\u{feff}<p>Résumé</p>"),
            (
                ArtifactKind::Markdown,
                "\u{feff}# Notes\n\n| Item | Detail |\n|---|---|\n| A | B |\n\n    <&>",
            ),
            (ArtifactKind::Mermaid, "graph TD\nA[<x & y>] --> B"),
            (ArtifactKind::Markdown, ""),
        ] {
            let ordinary = render_page(kind, source);
            let limit = ordinary.html.len();
            assert_eq!(render_bounded(kind, source, limit).unwrap(), ordinary);
            assert!(matches!(render_bounded(kind, source, limit - 1),
                Err(ArtifactError::TooLarge {size, limit: cap}) if cap == limit - 1 && size > cap));
        }
    }
}
