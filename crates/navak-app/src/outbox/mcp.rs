//! A held call of an MCP tool as the card reads it (protocol 1.29), without
//! GPUI: the engine sends the call's arguments as a JSON object in
//! [`OutboxEntry::text`], with secrets masked. The card shows them as the
//! fields of a letter or a message (to, subject, text, channel, attachments)
//! and every other key as «key: value», never as raw JSON; it says plainly
//! when Navak does not know the tool.
//!
//! Edits go back to the engine as the whole object (`outbox.edit`). A
//! masked value stands for a secret the window never sees: left as shown it
//! is sent as it was, changed in place it could not be told from what it
//! was, so the engine refuses it (`bad_request`). The checks here catch that
//! before anything is sent and say which value it was.

use navak_ipc::{OutboxEntry, OutboxMcp};
use serde_json::{Map, Value};

use super::strings::OutboxStrings;
use super::visible;

/// Marks of a value the engine masked, as `navak-redact` writes them and the
/// engine's edit check reads them.
pub const MASK_MARKS: [&str; 3] = [
    "‹secret:",
    "‹секрет:",
    "[text not kept: secret masking is unavailable]",
];

/// Longest recipient a button names before it is cut with `…`.
const LABEL_RECIPIENT_CHARS: usize = 48;

/// Whether `text` holds a masked value.
pub fn is_masked(text: &str) -> bool {
    MASK_MARKS.iter().any(|mark| text.contains(mark))
}

/// What kind of outward call an entry is, by its class and arguments.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum McpKind {
    /// A letter: a message with a subject, copies or an e-mail address.
    Mail,
    /// A chat message.
    Message,
    /// A post, comment or publication.
    Post,
    /// The classifier does not know the server or the tool.
    Unknown,
    /// Another outward class (a push, a pull request, an owner's class).
    Other,
}

/// The role of one argument on the card.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum Role {
    /// Who it goes to.
    To,
    /// Copies.
    Cc,
    /// Hidden copies.
    Bcc,
    /// The subject or title.
    Subject,
    /// The channel, chat, room or thread.
    Channel,
    /// The text itself.
    Body,
    /// Attached files.
    Attachments,
    /// Any other key, shown as «key: value».
    Other,
}

impl Role {
    /// The role of a key, by its name.
    pub fn of(key: &str) -> Self {
        let key = key.to_ascii_lowercase().replace('-', "_");
        match key.as_str() {
            "to" | "recipient" | "recipients" | "email" | "emails" | "address" | "addresses"
            | "user" | "user_id" | "username" => Self::To,
            "cc" => Self::Cc,
            "bcc" => Self::Bcc,
            "subject" | "title" | "headline" => Self::Subject,
            "channel" | "channel_id" | "chat" | "chat_id" | "room" | "room_id" | "thread"
            | "thread_ts" | "thread_id" | "conversation" | "conversation_id" | "repo"
            | "repository" => Self::Channel,
            "body" | "text" | "message" | "content" | "html" | "html_body" | "markdown"
            | "comment" | "description" | "caption" | "status" | "plain_text" | "text_body" => {
                Self::Body
            }
            "attachments" | "attachment" | "files" | "file" | "file_path" | "file_paths"
            | "media" | "images" => Self::Attachments,
            _ => Self::Other,
        }
    }
}

/// One argument of the call as the card shows it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct McpField {
    /// The key in the arguments, as it came (draw it through [`visible`]).
    pub key: String,
    /// What the card calls it.
    pub role: Role,
    /// The value as it may be drawn: a string whole, with its line breaks,
    /// spaces and tabs; a list of strings joined with `, `; anything else as
    /// indented JSON. Invisible characters are made visible.
    pub value: String,
    /// The value is, or holds, a masked secret.
    pub masked: bool,
    /// The value can be changed in place: a plain string without a mask.
    pub editable: bool,
}

/// The arguments of a call as the card shows them.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum McpArgs {
    /// Read as fields: the known roles first, then the other keys.
    Fields(Vec<McpField>),
    /// Not a JSON object: shown as it came, made visible.
    Raw(String),
}

impl McpArgs {
    /// A conventional, unique mail field can use just its translated name in the editor.
    pub(super) fn editor_label(&self, s: &OutboxStrings, key: &str, mail: bool) -> String {
        let Some(field) = self.fields().iter().find(|field| field.key == key) else {
            return visible(key);
        };
        if mail
            && matches!(
                key,
                "to" | "cc" | "bcc" | "subject" | "body" | "attachments"
            )
            && self
                .fields()
                .iter()
                .filter(|other| other.role == field.role)
                .nth(1)
                .is_none()
            && let Some(label) = role_label(s, field.role)
        {
            return label.to_owned();
        }
        role_text(s, field)
    }

    /// The card already prints the whole destination in a labelled argument.
    pub fn shows_recipient(&self, recipient: &str) -> bool {
        self.fields().iter().any(|field| {
            matches!(field.role, Role::To | Role::Cc | Role::Bcc | Role::Channel)
                && (recipient == field.value
                    || recipient
                        .strip_prefix(&field.key)
                        .and_then(|s| s.strip_prefix(": "))
                        == Some(field.value.as_str()))
        })
    }

    /// The fields, or none for raw arguments.
    pub fn fields(&self) -> &[McpField] {
        match self {
            Self::Fields(fields) => fields,
            Self::Raw(_) => &[],
        }
    }

    /// Whether any field can be changed in place.
    pub fn has_editable(&self) -> bool {
        self.fields().iter().any(|field| field.editable)
    }
}

/// Reads the arguments of a call.
pub fn read_args(text: &str) -> McpArgs {
    let Ok(Value::Object(map)) = serde_json::from_str::<Value>(text) else {
        return McpArgs::Raw(visible(text));
    };
    let mut fields: Vec<McpField> = map.iter().map(|(key, value)| field(key, value)).collect();
    // Known roles first, in the order a letter reads; the key keeps the order stable.
    fields.sort_by(|a, b| (a.role, &a.key).cmp(&(b.role, &b.key)));
    McpArgs::Fields(fields)
}

fn field(key: &str, value: &Value) -> McpField {
    let role = Role::of(key);
    let masked = holds_mask(value);
    let (text, editable) = match value {
        Value::String(text) => (visible(text), !masked),
        Value::Array(items) if items.iter().all(Value::is_string) && !items.is_empty() => (
            visible(
                &items
                    .iter()
                    .filter_map(Value::as_str)
                    .collect::<Vec<_>>()
                    .join(", "),
            ),
            false,
        ),
        Value::Null | Value::Bool(_) | Value::Number(_) => (value.to_string(), false),
        Value::Array(_) | Value::Object(_) => (
            visible(&serde_json::to_string_pretty(value).unwrap_or_default()),
            false,
        ),
    };
    McpField {
        key: key.to_owned(),
        role,
        value: text,
        masked,
        editable,
    }
}

fn holds_mask(value: &Value) -> bool {
    match value {
        Value::String(text) => is_masked(text),
        Value::Array(items) => items.iter().any(holds_mask),
        Value::Object(map) => map.values().any(holds_mask),
        Value::Null | Value::Bool(_) | Value::Number(_) => false,
    }
}

/// The kind of an entry that is a call of an MCP tool, or `None` for one that
/// is not.
pub fn kind(entry: &OutboxEntry) -> Option<McpKind> {
    entry.mcp.as_ref()?;
    Some(match entry.class.as_str() {
        "unknown" => McpKind::Unknown,
        "message" if is_mail(entry, &read_args(&entry.text)) => McpKind::Mail,
        "message" => McpKind::Message,
        "post" | "comment" | "publish" => McpKind::Post,
        _ => McpKind::Other,
    })
}

pub(super) fn is_mail(entry: &OutboxEntry, args: &McpArgs) -> bool {
    if entry.class != "message" {
        return false;
    }
    let fields = args.fields();
    let mail_keys = fields
        .iter()
        .any(|f| matches!(f.role, Role::Subject | Role::Cc | Role::Bcc));
    let channel = fields.iter().any(|f| f.role == Role::Channel);
    let address = entry.recipient.contains('@')
        || fields
            .iter()
            .any(|f| f.role == Role::To && f.value.contains('@'));
    (!channel && (mail_keys || address)) || entry.mcp.as_ref().is_some_and(mail_tool)
}

fn mail_tool(mcp: &OutboxMcp) -> bool {
    let name = format!("{} {}", mcp.server, mcp.tool).to_ascii_lowercase();
    ["mail", "gmail", "outlook", "smtp"]
        .iter()
        .any(|word| name.contains(word))
}

/// A tool's name in words: `send_email` and `sendEmail` read «send email».
pub fn tool_words(tool: &str) -> String {
    let mut out = String::with_capacity(tool.len() + 4);
    let mut previous_lower = false;
    for ch in tool.chars() {
        if ch == '_' || ch == '-' || ch == '.' {
            if !out.ends_with(' ') && !out.is_empty() {
                out.push(' ');
            }
            previous_lower = false;
            continue;
        }
        if ch.is_uppercase() && previous_lower {
            out.push(' ');
        }
        previous_lower = ch.is_lowercase() || ch.is_ascii_digit();
        out.extend(ch.to_lowercase());
    }
    visible(out.trim())
}

/// The kind in words, for the card's head and the list.
pub fn kind_text(s: &OutboxStrings, kind: McpKind) -> &'static str {
    match kind {
        McpKind::Mail => s.mcp_kinds[0],
        McpKind::Message => s.mcp_kinds[1],
        McpKind::Post => s.mcp_kinds[2],
        McpKind::Unknown => s.mcp_kinds[3],
        McpKind::Other => s.mcp_kinds[4],
    }
}

/// «server · tool» for a line of the list.
pub fn call_line(mcp: &OutboxMcp) -> String {
    format!("{} · {}", visible(&mcp.server), tool_words(&mcp.tool))
}

/// The server and the tool in words for the card: the tool by its words and
/// its own name, so nothing about it is hidden.
pub fn call_text(s: &OutboxStrings, mcp: &OutboxMcp) -> String {
    s.mcp_call
        .replace("{server}", &visible(&mcp.server))
        .replace("{words}", &tool_words(&mcp.tool))
        .replace("{tool}", &visible(&mcp.tool))
}

/// The label of a field.
pub fn role_text(s: &OutboxStrings, field: &McpField) -> String {
    let key = visible(&field.key);
    match role_label(s, field.role) {
        Some(label) => format!("{label} ({key})"),
        None => key,
    }
}

fn role_label(s: &OutboxStrings, role: Role) -> Option<&'static str> {
    let at = match role {
        Role::To => 0,
        Role::Cc => 1,
        Role::Bcc => 2,
        Role::Subject => 3,
        Role::Channel => 4,
        Role::Body => 5,
        Role::Attachments => 6,
        Role::Other => return None,
    };
    Some(s.mcp_roles[at])
}

/// The fields that can be changed in place, with their text as it is (not
/// made visible): what the editors start from. In the card's order.
pub fn editable_values(shown: &str) -> Vec<(String, String)> {
    let Ok(Value::Object(map)) = serde_json::from_str::<Value>(shown) else {
        return Vec::new();
    };
    read_args(shown)
        .fields()
        .iter()
        .filter(|field| field.editable)
        .filter_map(|field| match map.get(&field.key) {
            Some(Value::String(text)) => Some((field.key.clone(), text.clone())),
            _ => None,
        })
        .collect()
}

fn short(text: &str) -> String {
    let flat = visible(text).replace('\n', " ");
    if flat.chars().count() <= LABEL_RECIPIENT_CHARS {
        return flat;
    }
    let mut cut: String = flat.chars().take(LABEL_RECIPIENT_CHARS).collect();
    cut.push('…');
    cut
}

/// Who a message goes to for the button: the recipient the engine read, or
/// the first «to» or channel field.
fn addressee(entry: &OutboxEntry) -> Option<String> {
    if !entry.recipient.trim().is_empty() {
        return Some(short(&entry.recipient));
    }
    let args = read_args(&entry.text);
    args.fields()
        .iter()
        .find(|f| matches!(f.role, Role::To | Role::Channel) && !f.value.is_empty())
        .map(|f| short(&f.value))
}

/// The words of the approve button: what pressing it does. A command keeps
/// «Send»; a call names the letter, the message or the tool.
pub fn send_label(s: &OutboxStrings, entry: &OutboxEntry) -> String {
    let (Some(kind), Some(mcp)) = (kind(entry), entry.mcp.as_ref()) else {
        return s.send.to_owned();
    };
    let to = addressee(entry);
    match (kind, to) {
        (McpKind::Mail, Some(to)) => s.send_mail.replace("{to}", &to),
        (McpKind::Mail, None) => s.send_mail_bare.to_owned(),
        (McpKind::Message, Some(to)) => s.send_message.replace("{to}", &to),
        (McpKind::Message, None) => s.send_message_bare.to_owned(),
        (McpKind::Post, _) => s.send_post.replace("{tool}", &tool_words(&mcp.tool)),
        (McpKind::Unknown | McpKind::Other, _) => s
            .send_call
            .replace("{tool}", &visible(&mcp.tool))
            .replace("{server}", &visible(&mcp.server)),
    }
}

// --- Editing ----------------------------------------------------------------------

/// Why an edit of a call's arguments is not sent.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum McpEditError {
    /// The text is not JSON: where reading stopped.
    NotJson {
        /// Line, from 1.
        line: usize,
        /// Column, from 1.
        column: usize,
    },
    /// The text is JSON, but not an object.
    NotObject,
    /// A masked value was changed in place or moved: the engine could not
    /// tell what it stands for. The path of the value.
    MaskedChanged(String),
    /// A field was edited that cannot be changed in place (masked or not a
    /// plain string).
    NotEditable(String),
}

/// The arguments the card showed (`shown`) with the strings of `edits`
/// (key, new text) put in their place, as the text `outbox.edit` takes.
/// Only plain unmasked strings are changed in place; any other key is
/// refused, so a masked value always goes back exactly as shown.
pub fn apply_field_edits(shown: &str, edits: &[(String, String)]) -> Result<String, McpEditError> {
    let Ok(Value::Object(mut map)) = serde_json::from_str::<Value>(shown) else {
        return Err(McpEditError::NotObject);
    };
    for (key, text) in edits {
        match map.get_mut(key) {
            Some(Value::String(was)) if !is_masked(was) => *was = text.clone(),
            _ => return Err(McpEditError::NotEditable(visible(key))),
        }
    }
    serde_json::to_string_pretty(&Value::Object(map)).map_err(|_| McpEditError::NotObject)
}

/// Checks an edit of the whole arguments before it goes: JSON, an object,
/// and every masked value left exactly where and as it was shown.
pub fn check_json_edit(shown: &str, edited: &str) -> Result<(), McpEditError> {
    let value: Value = serde_json::from_str(edited).map_err(|error| McpEditError::NotJson {
        line: error.line(),
        column: error.column(),
    })?;
    let Value::Object(map) = &value else {
        return Err(McpEditError::NotObject);
    };
    let shown: Option<Value> = serde_json::from_str(shown).ok();
    check_object(map, shown.as_ref(), "")
}

/// Rebase a JSON draft onto the new projection. A newly hidden replacement
/// cannot be represented by the same marker as its original. Restore that path
/// (or omit a newly inserted key), and tell the editor to explain the refusal.
pub(super) fn project_draft(
    base: &str,
    draft: &str,
    refresh: bool,
    mask: &impl Fn(&str) -> Option<String>,
) -> Option<(String, bool)> {
    use navak_core::outbox::project_outbox_json;
    let projected_base = project_outbox_json(base, mask)?;
    let Some(projected) = project_outbox_json(draft, mask) else {
        // Allow normal, incomplete typing. On a new fingerprint snapshot, a
        // malformed draft may contain escaped text we can no longer identify.
        return (!refresh
            && serde_json::from_str::<Value>(draft).is_err()
            && clean_fragment(draft, mask))
        .then(|| (draft.to_owned(), false));
    };
    if projected == draft {
        return Some((projected, false));
    }
    let old: Value = serde_json::from_str(base).ok()?;
    let safe: Value = serde_json::from_str(&projected_base).ok()?;
    let typed: Value = serde_json::from_str(draft).ok()?;
    let mut visible: Value = serde_json::from_str(&projected).ok()?;
    let mut refused = false;
    restore_hidden(&mut visible, &typed, Some(&old), Some(&safe), &mut refused);
    Some((serde_json::to_string_pretty(&visible).ok()?, refused))
}

/// In an incomplete edit, JSON escapes can conceal a match from a scan of the
/// source text. Inspect each closed or unfinished string before leaving it visible.
fn clean_fragment(draft: &str, mask: &impl Fn(&str) -> Option<String>) -> bool {
    if mask(draft).is_some() {
        return false;
    }
    let mut chars = draft.char_indices();
    while let Some((start, ch)) = chars.next() {
        if ch != '"' {
            continue;
        }
        let mut end = draft.len();
        while let Some((at, ch)) = chars.next() {
            match ch {
                '\\' => {
                    chars.next();
                }
                '"' => {
                    end = at;
                    break;
                }
                _ => {}
            }
        }
        let content = &draft[start + 1..end];
        if content.contains('\\') {
            let Ok(decoded) = serde_json::from_str::<String>(&format!("\"{content}\"")) else {
                return false;
            };
            if mask(&decoded).is_some() {
                return false;
            }
        }
    }
    true
}

fn restore_hidden(
    visible: &mut Value,
    typed: &Value,
    old: Option<&Value>,
    safe: Option<&Value>,
    refused: &mut bool,
) -> bool {
    if visible == typed || old == Some(typed) {
        return true;
    }
    match visible {
        Value::Object(map) => {
            map.retain(|k, v| {
                restore_hidden(
                    v,
                    &typed[k.as_str()],
                    old.and_then(|o| o.get(k)),
                    safe.and_then(|o| o.get(k)),
                    refused,
                )
            });
            return true;
        }
        Value::Array(items) => {
            if items.iter_mut().enumerate().all(|(i, v)| {
                restore_hidden(
                    v,
                    &typed[i],
                    old.and_then(|o| o.get(i)),
                    safe.and_then(|o| o.get(i)),
                    refused,
                )
            }) {
                return true;
            }
        }
        _ => {}
    }
    *refused = true;
    if let Some(original) = safe {
        *visible = original.clone();
        true
    } else {
        false
    }
}

fn check_object(
    map: &Map<String, Value>,
    shown: Option<&Value>,
    path: &str,
) -> Result<(), McpEditError> {
    for (key, value) in map {
        let at = if path.is_empty() {
            key.clone()
        } else {
            format!("{path}.{key}")
        };
        check_value(value, shown.and_then(|s| s.get(key)), &at)?;
    }
    Ok(())
}

fn check_value(value: &Value, shown: Option<&Value>, path: &str) -> Result<(), McpEditError> {
    match value {
        Value::String(text) => {
            let same = matches!(shown, Some(Value::String(was)) if was == text);
            if is_masked(text) && !same {
                return Err(McpEditError::MaskedChanged(visible(path)));
            }
            Ok(())
        }
        Value::Object(map) => check_object(map, shown, path),
        Value::Array(items) => {
            for (index, item) in items.iter().enumerate() {
                check_value(
                    item,
                    shown.and_then(|s| s.get(index)),
                    &format!("{path}[{index}]"),
                )?;
            }
            Ok(())
        }
        Value::Null | Value::Bool(_) | Value::Number(_) => Ok(()),
    }
}

/// An edit refusal in words.
pub fn edit_error_text(s: &OutboxStrings, error: &McpEditError) -> String {
    match error {
        McpEditError::NotJson { line, column } => s
            .err_mcp_not_json
            .replace("{line}", &line.to_string())
            .replace("{column}", &column.to_string()),
        McpEditError::NotObject => s.err_mcp_not_object.to_owned(),
        McpEditError::MaskedChanged(path) => s.err_mcp_masked.replace("{key}", path),
        McpEditError::NotEditable(key) => s.err_mcp_not_editable.replace("{key}", key),
    }
}

#[cfg(test)]
mod tests {
    use navak_core::model::SessionId;
    use navak_ipc::{OutboxState, TextSource};

    use super::*;
    use crate::i18n::Language;

    fn call(class: &str, recipient: &str, server: &str, tool: &str, text: &str) -> OutboxEntry {
        OutboxEntry {
            id: "m".to_owned(),
            session_id: SessionId("s1".to_owned()),
            class: class.to_owned(),
            recipient: recipient.to_owned(),
            text: text.to_owned(),
            source: TextSource::Agent,
            translation: None,
            idempotency_key: "k".to_owned(),
            state: OutboxState::Pending,
            cwd: None,
            edited: false,
            revision: 0,
            failure: None,
            created_at: 1,
            decided_at: None,
            finished_at: None,
            result: None,
            mcp: Some(OutboxMcp {
                server: server.to_owned(),
                tool: tool.to_owned(),
            }),
        }
    }

    fn roles(args: &McpArgs) -> Vec<(Role, &str)> {
        args.fields()
            .iter()
            .map(|f| (f.role, f.key.as_str()))
            .collect()
    }

    #[test]
    fn late_masks_keep_safe_json_drafts_and_stop_unrepresentable_changes() {
        let old = r#"{"a":"fixture\nprivate","b":"old"}"#;
        let mask = |s: &str| {
            s.contains("fixture\nprivate")
                .then(|| "‹secret: known-secret›".into())
        };
        let (safe, refused) = project_draft(old, &old.replace("old", "new"), true, &mask).unwrap();
        let value: Value = serde_json::from_str(&safe).unwrap();
        assert!(!refused);
        assert_eq!(value["b"], "new");
        assert_eq!(value["a"], "‹secret: known-secret›");
        let (safe, refused) = project_draft(
            old,
            r#"{"a":"fixture\nprivate!","b":"new","extra":"fixture\nprivate"}"#,
            true,
            &mask,
        )
        .unwrap();
        assert!(refused);
        assert_eq!(serde_json::from_str::<Value>(&safe).unwrap(), value);
        assert!(project_draft(old, r#"{"a":"fixture\nprivate""#, true, &mask).is_none());
        assert!(project_draft(old, r#"{"a":"fixture\u000aprivate""#, false, &mask).is_none());
        assert!(project_draft(old, r#"{"fixture\nprivate":1}"#, false, &mask).is_none());
    }

    #[test]
    fn a_typical_email_reads_as_a_letter_with_its_text_whole() {
        let text = r#"{"body":"Hi Ann,\n\n  the figures:\t42\n","subject":"May report","to":"ann@example.com","cc":["bob@example.com","eve@example.com"]}"#;
        let entry = call("message", "ann@example.com", "gmail", "send_email", text);
        assert_eq!(kind(&entry), Some(McpKind::Mail));
        let args = read_args(text);
        assert_eq!(
            roles(&args),
            [
                (Role::To, "to"),
                (Role::Cc, "cc"),
                (Role::Subject, "subject"),
                (Role::Body, "body"),
            ]
        );
        let body = &args.fields()[3];
        // Line breaks, leading spaces and tabs stay as they were.
        assert_eq!(body.value, "Hi Ann,\n\n  the figures:\t42\n");
        assert!(body.editable && !body.masked);
        let cc = &args.fields()[1];
        assert_eq!(cc.value, "bob@example.com, eve@example.com");
        assert!(!cc.editable, "a list is edited as JSON");
        let en = &Language::English.strings().outbox;
        assert_eq!(send_label(en, &entry), "Send the email to ann@example.com");
        let ru = &Language::Russian.strings().outbox;
        assert_eq!(send_label(ru, &entry), "Отправить письмо ann@example.com");
        assert_eq!(kind_text(ru, McpKind::Mail), "Письмо");
    }

    #[test]
    fn only_unambiguous_standard_mail_fields_shorten_their_editor_labels() {
        let mail =
            read_args(r#"{"to":"a","cc":"b","subject":"s","body":"text","custom_field":"v"}"#);
        let aliases =
            read_args(r#"{"to":"a","address":"b","body":"text","html_body":"html","title":"s"}"#);
        for (language, to, subject, body) in [
            (Language::Russian, "Кому", "Тема", "Текст"),
            (Language::English, "To", "Subject", "Text"),
        ] {
            let s = &language.strings().outbox;
            assert_eq!(mail.editor_label(s, "to", true), to);
            assert_eq!(mail.editor_label(s, "subject", true), subject);
            assert_eq!(mail.editor_label(s, "body", true), body);
            assert_eq!(mail.editor_label(s, "custom_field", true), "custom_field");
            assert_eq!(
                mail.editor_label(s, "body", false),
                format!("{body} (body)")
            );
            assert_eq!(aliases.editor_label(s, "to", true), format!("{to} (to)"));
            assert_eq!(
                aliases.editor_label(s, "address", true),
                format!("{to} (address)")
            );
            assert_eq!(
                aliases.editor_label(s, "body", true),
                format!("{body} (body)")
            );
            assert_eq!(
                aliases.editor_label(s, "title", true),
                format!("{subject} (title)")
            );
            assert_eq!(role_text(s, &mail.fields()[0]), format!("{to} (to)"));
        }
    }

    #[test]
    fn a_typical_chat_message_reads_as_a_message_to_its_channel() {
        let text = r##"{"channel":"#general","text":"Deploy is done"}"##;
        let entry = call("message", "", "slack", "post_message", text);
        assert_eq!(kind(&entry), Some(McpKind::Message));
        let args = read_args(text);
        assert_eq!(
            roles(&args),
            [(Role::Channel, "channel"), (Role::Body, "text")]
        );
        let en = &Language::English.strings().outbox;
        // No recipient read by the engine: the channel names it.
        assert_eq!(send_label(en, &entry), "Send the message to #general");
    }

    #[test]
    fn unknown_keys_show_as_key_and_value_after_the_known_ones() {
        let text = r#"{"zeta":1,"alpha":true,"note":null,"to":"x@y.z"}"#;
        let args = read_args(text);
        assert_eq!(
            roles(&args),
            [
                (Role::To, "to"),
                (Role::Other, "alpha"),
                (Role::Other, "note"),
                (Role::Other, "zeta"),
            ]
        );
        let values: Vec<&str> = args.fields().iter().map(|f| f.value.as_str()).collect();
        assert_eq!(values, ["x@y.z", "true", "null", "1"]);
        let s = &Language::English.strings().outbox;
        assert_eq!(role_text(s, &args.fields()[1]), "alpha");
        assert_eq!(role_text(s, &args.fields()[0]), "To (to)");
        assert!(!args.fields()[3].editable, "a number is edited as JSON");
    }

    #[test]
    fn nested_objects_and_arrays_show_as_indented_json() {
        let text = r#"{"blocks":[{"type":"text","text":"a"}],"meta":{"k":"v","n":[1,2]}}"#;
        let args = read_args(text);
        let meta = args
            .fields()
            .iter()
            .find(|f| f.key == "meta")
            .expect("meta");
        assert!(meta.value.contains('\n'), "{}", meta.value);
        assert!(meta.value.contains("\"k\": \"v\""), "{}", meta.value);
        let blocks = &args.fields().iter().find(|f| f.key == "blocks").expect("b");
        assert!(blocks.value.starts_with('['));
        assert!(!args.has_editable());
    }

    #[test]
    fn a_very_long_text_is_shown_whole() {
        let long = "word ".repeat(40_000) + "\nend";
        let text = serde_json::json!({ "text": long }).to_string();
        let args = read_args(&text);
        assert_eq!(args.fields()[0].value, long);
    }

    #[test]
    fn hidden_values_are_marked_and_never_edited_in_place() {
        let text =
            r#"{"auth":{"token":"‹secret: github-token›"},"key":"‹секрет: api-key›","text":"hi"}"#;
        let args = read_args(text);
        let by_key = |k: &str| args.fields().iter().find(|f| f.key == k).expect("key");
        assert!(by_key("key").masked && !by_key("key").editable);
        assert!(by_key("auth").masked, "a nested secret marks its field");
        assert!(!by_key("text").masked && by_key("text").editable);
        assert_eq!(
            editable_values(text),
            [("text".to_owned(), "hi".to_owned())]
        );
        assert_eq!(
            apply_field_edits(text, &[("key".to_owned(), "plain".to_owned())]),
            Err(McpEditError::NotEditable("key".to_owned()))
        );
        let edited = apply_field_edits(text, &[("text".to_owned(), "hello".to_owned())])
            .expect("a plain field changes");
        let value: Value = serde_json::from_str(&edited).expect("JSON");
        assert_eq!(value["key"], "‹секрет: api-key›");
        assert_eq!(value["auth"]["token"], "‹secret: github-token›");
        assert_eq!(value["text"], "hello");
    }

    #[test]
    fn a_json_edit_keeps_hidden_values_where_and_as_they_were_shown() {
        let shown = r#"{"auth":{"token":"‹secret: t›"},"list":["‹secret: a›"],"text":"hi"}"#;
        assert_eq!(
            check_json_edit(
                shown,
                r#"{"auth":{"token":"‹secret: t›"},"list":["‹secret: a›"],"text":"new"}"#
            ),
            Ok(())
        );
        // The whole value replaced with a plain one is allowed: it is sent as typed.
        assert_eq!(
            check_json_edit(
                shown,
                r#"{"auth":{"token":"new-token"},"list":[],"text":"hi"}"#
            ),
            Ok(())
        );
        assert_eq!(
            check_json_edit(shown, r#"{"auth":{"token":"‹secret: t›!"},"text":"hi"}"#),
            Err(McpEditError::MaskedChanged("auth.token".to_owned()))
        );
        // Moved to another key.
        assert_eq!(
            check_json_edit(shown, r#"{"auth":{},"copy":"‹secret: t›","text":"hi"}"#),
            Err(McpEditError::MaskedChanged("copy".to_owned()))
        );
        assert_eq!(
            check_json_edit(shown, r#"{"list":["x","‹secret: a›"]}"#),
            Err(McpEditError::MaskedChanged("list[1]".to_owned()))
        );
        assert_eq!(
            check_json_edit(shown, "{\n  \"text\": \"hi\",\n}"),
            Err(McpEditError::NotJson { line: 3, column: 1 })
        );
        assert_eq!(
            check_json_edit(shown, "\"hi\""),
            Err(McpEditError::NotObject)
        );
    }

    #[test]
    fn an_unknown_tool_is_shown_honestly_and_not_as_a_letter() {
        let text = r#"{"to":"ann@example.com","subject":"x","body":"y"}"#;
        let entry = call("unknown", "ann@example.com", "acme", "doThing", text);
        assert_eq!(kind(&entry), Some(McpKind::Unknown));
        let ru = &Language::Russian.strings().outbox;
        assert_eq!(kind_text(ru, McpKind::Unknown), "Незнакомый инструмент");
        assert!(
            ru.mcp_unknown_tool
                .contains("Navak не знает этот инструмент")
        );
        assert_eq!(send_label(ru, &entry), "Вызвать «doThing» на «acme»");
        let en = &Language::English.strings().outbox;
        assert_eq!(send_label(en, &entry), "Call «doThing» on «acme»");
        assert_eq!(
            call_text(en, entry.mcp.as_ref().expect("mcp")),
            "Server «acme» · tool «do thing» (doThing)"
        );
    }

    #[test]
    fn arguments_that_are_not_an_object_are_shown_as_they_came() {
        assert_eq!(
            read_args("[1,2]\u{202E}"),
            McpArgs::Raw("[1,2]<U+202E>".to_owned())
        );
        assert_eq!(read_args("{}"), McpArgs::Fields(Vec::new()));
    }

    #[test]
    fn invisible_characters_in_keys_and_values_are_made_visible() {
        let text = "{\"to\":\"ann\u{200B}@example.com\",\"x\u{202E}\":\"v\"}";
        let args = read_args(text);
        assert_eq!(args.fields()[0].value, "ann<U+200B>@example.com");
        let s = &Language::English.strings().outbox;
        assert_eq!(role_text(s, &args.fields()[1]), "x<U+202E>");
    }

    #[test]
    fn tool_names_read_as_words() {
        assert_eq!(tool_words("send_email"), "send email");
        assert_eq!(tool_words("sendEmail"), "send email");
        assert_eq!(tool_words("chat.postMessage"), "chat post message");
    }

    #[test]
    fn a_long_recipient_is_cut_on_the_button_only() {
        let to = "a".repeat(100) + "@example.com";
        let entry = call("message", &to, "mail", "send", r#"{"subject":"s"}"#);
        let en = &Language::English.strings().outbox;
        let label = send_label(en, &entry);
        assert!(label.ends_with('…'), "{label}");
        assert!(label.chars().count() < 80, "{label}");
    }

    #[test]
    fn a_command_keeps_the_plain_send_label() {
        let mut entry = call("git_push", "origin", "x", "y", "git push");
        entry.mcp = None;
        let s = &Language::English.strings().outbox;
        assert_eq!(kind(&entry), None);
        assert_eq!(send_label(s, &entry), s.send);
    }
}
#[test]
fn only_an_identical_address_field_replaces_the_recipient_summary() {
    let args = read_args(r##"{"to":"mira@example.test","channel":"#releases","body":"other"}"##);
    for same in ["mira@example.test", "to: mira@example.test", "#releases"] {
        assert!(args.shows_recipient(same));
    }
    for different in [
        "mira",
        "previous@example.test",
        "to: mira@example.test; cc: other",
        "other",
    ] {
        assert!(!args.shows_recipient(different));
    }
    assert!(!read_args("mira@example.test").shows_recipient("mira@example.test"));
}
