//! JSON with comments, as VS Code and Claude Code write `launch.json`.
//!
//! Comments and trailing commas become spaces, so `serde_json` can read the rest and its
//! line and column numbers still point at the original text. A dependency for this would be
//! larger than the twenty lines it saves.

/// `text` with `//` and `/* */` comments and trailing commas replaced by spaces. Text inside
/// strings is left alone; newlines inside block comments are kept.
pub(crate) fn strip(text: &str) -> String {
    let bytes = text.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    let mut in_string = false;
    while i < bytes.len() {
        let b = bytes[i];
        if in_string {
            out.push(b);
            if b == b'\\' && i + 1 < bytes.len() {
                out.push(bytes[i + 1]);
                i += 2;
                continue;
            }
            if b == b'"' {
                in_string = false;
            }
            i += 1;
            continue;
        }
        match (b, bytes.get(i + 1)) {
            (b'"', _) => {
                in_string = true;
                out.push(b);
                i += 1;
            }
            (b'/', Some(b'/')) => {
                while i < bytes.len() && bytes[i] != b'\n' {
                    out.push(b' ');
                    i += 1;
                }
            }
            (b'/', Some(b'*')) => {
                out.extend_from_slice(b"  ");
                i += 2;
                while i < bytes.len() && !(bytes[i] == b'*' && bytes.get(i + 1) == Some(&b'/')) {
                    out.push(if bytes[i] == b'\n' { b'\n' } else { b' ' });
                    i += 1;
                }
                if i < bytes.len() {
                    out.extend_from_slice(b"  ");
                    i += 2;
                }
            }
            _ => {
                out.push(b);
                i += 1;
            }
        }
    }
    drop_trailing_commas(&mut out);
    // Only ASCII bytes were replaced by ASCII spaces, so the text is still UTF-8; the lossy
    // conversion never changes anything and avoids an error path that cannot happen.
    String::from_utf8_lossy(&out).into_owned()
}

/// Replaces a comma that is followed (after whitespace) by `}` or `]` with a space.
fn drop_trailing_commas(out: &mut [u8]) {
    let mut in_string = false;
    let mut i = 0;
    while i < out.len() {
        let b = out[i];
        if in_string {
            if b == b'\\' {
                i += 2;
                continue;
            }
            if b == b'"' {
                in_string = false;
            }
        } else if b == b'"' {
            in_string = true;
        } else if b == b',' {
            let next = out[i + 1..]
                .iter()
                .copied()
                .find(|c| !c.is_ascii_whitespace());
            if matches!(next, Some(b'}' | b']')) {
                out[i] = b' ';
            }
        }
        i += 1;
    }
}

#[cfg(test)]
mod tests {
    use super::strip;

    #[test]
    fn comments_and_trailing_commas_are_removed_but_strings_kept() {
        let text = r#"{
  // line comment
  "a": "x // not a comment", /* block
  comment */ "b": [1, 2,],
  "c": "quote \" /* still string */",
}"#;
        let value: serde_json::Value = serde_json::from_str(&strip(text)).unwrap();
        assert_eq!(value["a"], "x // not a comment");
        assert_eq!(value["b"], serde_json::json!([1, 2]));
        assert_eq!(value["c"], "quote \" /* still string */");
    }

    #[test]
    fn line_numbers_survive() {
        let text = "{\n/* a\nb */\n\"a\": nope\n}";
        let err = serde_json::from_str::<serde_json::Value>(&strip(text)).unwrap_err();
        assert_eq!(err.line(), 4);
    }
}
