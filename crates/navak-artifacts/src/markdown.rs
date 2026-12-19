use pulldown_cmark::{CowStr, Event, Options, Parser, Tag, html};
use std::fmt;

use crate::{ArtifactError, Result};

/// Renders Markdown to an HTML fragment.
///
/// Raw HTML in the source (blocks and inline tags) is turned into text, so it is shown escaped
/// rather than executed: a document is not a page and must not carry its own scripts. Link and
/// image targets with schemes other than `http`, `https` and `mailto` are replaced with `#`,
/// because `javascript:` links would otherwise run under the page's inline-script allowance.
pub fn markdown_to_html(source: &str) -> String {
    let mut out = String::with_capacity(source.len() + source.len() / 2);
    html::push_html(&mut out, events(source));
    out
}

fn events(source: &str) -> impl Iterator<Item = Event<'_>> {
    let options = Options::ENABLE_TABLES
        | Options::ENABLE_STRIKETHROUGH
        | Options::ENABLE_TASKLISTS
        | Options::ENABLE_FOOTNOTES;
    Parser::new_ext(source, options).map(|event| match event {
        Event::Html(raw) | Event::InlineHtml(raw) => Event::Text(raw),
        Event::Start(Tag::Link {
            link_type,
            dest_url,
            title,
            id,
        }) => Event::Start(Tag::Link {
            link_type,
            dest_url: safe_url(dest_url),
            title,
            id,
        }),
        Event::Start(Tag::Image {
            link_type,
            dest_url,
            title,
            id,
        }) => Event::Start(Tag::Image {
            link_type,
            dest_url: safe_url(dest_url),
            title,
            id,
        }),
        other => other,
    })
}

/// Append directly to the page, reserving space for the closing markup on every write.
pub(crate) fn append_bounded(
    out: &mut String,
    source: &str,
    suffix: usize,
    limit: usize,
) -> Result<()> {
    struct Writer<'a> {
        out: &'a mut String,
        suffix: usize,
        limit: usize,
        attempted: usize,
    }
    impl fmt::Write for Writer<'_> {
        fn write_str(&mut self, text: &str) -> fmt::Result {
            self.attempted = self
                .out
                .len()
                .saturating_add(text.len())
                .saturating_add(self.suffix);
            if self.attempted > self.limit {
                return Err(fmt::Error);
            }
            if self.attempted > self.out.capacity() {
                let capacity = self
                    .out
                    .capacity()
                    .saturating_mul(2)
                    .max(self.attempted)
                    .min(self.limit);
                self.out.reserve_exact(capacity - self.out.len());
            }
            self.out.push_str(text);
            Ok(())
        }
    }
    let mut writer = Writer {
        out,
        suffix,
        limit,
        attempted: 0,
    };
    html::write_html_fmt(&mut writer, events(source)).map_err(|_| ArtifactError::TooLarge {
        size: writer.attempted,
        limit,
    })
}

/// Keeps relative targets and the few schemes a document legitimately links to.
fn safe_url(url: CowStr<'_>) -> CowStr<'_> {
    // Browsers drop ASCII whitespace and control characters inside a scheme ("java\tscript:"),
    // so the check looks at the URL the browser would see.
    let cleaned: String = url
        .chars()
        .filter(|c| !c.is_ascii_whitespace() && !c.is_control())
        .collect();
    let scheme_end = cleaned.find(':');
    let path_start = cleaned.find(['/', '?', '#']);
    let scheme = match (scheme_end, path_start) {
        (Some(colon), Some(path)) if path < colon => None,
        (Some(colon), _) => Some(cleaned[..colon].to_ascii_lowercase()),
        (None, _) => None,
    };
    match scheme.as_deref() {
        None | Some("http" | "https" | "mailto") => url,
        Some(_) => CowStr::Borrowed("#"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn script_in_markdown_comes_out_escaped() {
        let html = markdown_to_html(
            "# Title\n\n<script>alert(1)</script>\n\ntext <img src=x onerror=alert(2)> end\n",
        );
        assert!(!html.contains("<script"), "{html}");
        assert!(!html.contains("<img"), "{html}");
        assert!(html.contains("&lt;script&gt;"), "{html}");
        assert!(html.contains("<h1>Title</h1>"), "{html}");
    }

    #[test]
    fn javascript_links_are_neutralised_and_normal_links_kept() {
        let html = markdown_to_html(
            "[a](javascript:alert(1)) [b](JaVa\tScript:alert(1)) [c](https://example.test/x) [d](#sec) [e](data:text/html,x) ![i](vbscript:x)",
        );
        assert!(!html.to_ascii_lowercase().contains("javascript:"), "{html}");
        assert!(!html.contains("data:text"), "{html}");
        assert!(!html.contains("vbscript"), "{html}");
        assert!(html.contains("href=\"https://example.test/x\""), "{html}");
        assert!(html.contains("href=\"#sec\""), "{html}");
    }

    #[test]
    fn tables_and_code_render() {
        let html = markdown_to_html("| a | b |\n|---|---|\n| 1 | 2 |\n\n```\n<b>x</b>\n```\n");
        assert!(html.contains("<table>"), "{html}");
        assert!(html.contains("&lt;b&gt;x&lt;/b&gt;"), "{html}");
    }

    #[test]
    fn serializer_stops_before_appending_an_over_budget_fragment() {
        let mut html = String::from("<body>");
        let limit = 40;
        let tail = "</body>".len();
        let result = append_bounded(
            &mut html,
            "# Note\n\nA longer paragraph with ordinary text.",
            tail,
            limit,
        );
        assert!(matches!(result, Err(ArtifactError::TooLarge { size, limit: 40 }) if size > limit));
        assert!(html.starts_with("<body><h1>Note</h1>"));
        assert!(html.len() + tail <= limit && html.capacity() <= limit);
    }
}
