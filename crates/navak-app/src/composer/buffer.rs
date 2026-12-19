//! The text of the field: characters, the caret and the selection, and chips.
//!
//! Offsets are bytes of UTF-8, as in the text field of the window. A chip
//! covers a range of the text and is one unit for the caret and for
//! deletion: the caret never stands inside it, and a deletion that touches
//! it removes it whole. The caret also never splits a character as a reader
//! sees it ([`next_boundary`], [`previous_boundary`]): a letter with its
//! accents, an emoji with its skin tone or its joined parts, a flag.

use navak_ipc::PreviewPickedElement;
use std::borrow::Cow;
use std::ops::Range;

/// What a chip stands for. The text a chip covers is what goes to the
/// agent, so a sent message is the text as it reads.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ChipKind {
    /// A file or folder, relative to the session's folder: `@path`.
    Path(String),
    /// A command or skill of the agent: `/name`.
    Command(String),
    /// An element the owner selected in the project preview.
    PageElement(PreviewPickedElement),
}

impl ChipKind {
    /// The text the chip puts into the message. A path with whitespace or
    /// a quote goes in quotes, so the agent reads it as one path.
    pub fn wire(&self) -> String {
        match self {
            Self::Path(path) if path.chars().any(|c| c.is_whitespace() || c == '"') => {
                format!("@\"{}\"", path.replace('"', "\\\""))
            }
            Self::Path(path) => format!("@{path}"),
            Self::Command(name) => format!("/{name}"),
            Self::PageElement(element) => match element.snippet() {
                // Queue text can be delivered long after an identifier becomes private.
                Some(snippet) => format!("[{} · {snippet}]", element.structural_selector()),
                None => format!("[<{}> {}]", element.tag(), element.structural_selector()),
            },
        }
    }

    /// The compact label shown in place of the full reference.
    pub fn label(&self) -> Cow<'_, str> {
        match self {
            Self::Path(path) => path
                .trim_end_matches(['/', '\\'])
                .rsplit(['/', '\\'])
                .next()
                .filter(|name| !name.is_empty())
                .unwrap_or(path)
                .into(),
            Self::Command(name) => name.as_str().into(),
            Self::PageElement(element) => element.chip_label().into(),
        }
    }
}

/// A unit of text that the caret and deletion treat as one character.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Chip {
    /// The bytes of the text it covers.
    pub range: Range<usize>,
    /// What it stands for.
    pub kind: ChipKind,
}

/// The field's text with the caret, the selection and the chips.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Buffer {
    text: String,
    /// Where the selection started; equal to `head` when nothing is
    /// selected.
    anchor: usize,
    /// The caret.
    head: usize,
    /// Sorted by position, never overlapping, each on character boundaries.
    chips: Vec<Chip>,
}

impl Buffer {
    /// An empty buffer.
    pub fn new() -> Self {
        Self::default()
    }

    /// The text.
    pub fn text(&self) -> &str {
        &self.text
    }

    /// The caret.
    pub fn caret(&self) -> usize {
        self.head
    }

    /// Where the selection started.
    pub fn anchor(&self) -> usize {
        self.anchor
    }

    /// The selected bytes, lowest first; empty when nothing is selected.
    pub fn selection(&self) -> Range<usize> {
        self.anchor.min(self.head)..self.anchor.max(self.head)
    }

    /// The chips, in order.
    pub fn chips(&self) -> &[Chip] {
        &self.chips
    }

    /// Whether there is nothing to send: no text but whitespace.
    pub fn is_blank(&self) -> bool {
        self.text.trim().is_empty()
    }

    /// Replaces everything, as the text field reports it after an edit.
    /// Positions are moved to the nearest boundary; chips that do not fit
    /// the text are dropped.
    pub fn set(&mut self, text: String, anchor: usize, head: usize, chips: Vec<Chip>) {
        self.text = text;
        let mut chips: Vec<Chip> = chips
            .into_iter()
            .filter(|chip| {
                chip.range.start < chip.range.end
                    && chip.range.end <= self.text.len()
                    && self.text.is_char_boundary(chip.range.start)
                    && self.text.is_char_boundary(chip.range.end)
            })
            .collect();
        chips.sort_by_key(|chip| chip.range.start);
        // Overlapping chips cannot be one unit each: the later one goes.
        let mut kept: Vec<Chip> = Vec::with_capacity(chips.len());
        for chip in chips {
            if kept
                .last()
                .is_none_or(|last| last.range.end <= chip.range.start)
            {
                kept.push(chip);
            }
        }
        self.chips = kept;
        self.set_selection(anchor, head);
    }

    /// Puts the selection from `anchor` to `head`, each moved to the
    /// nearest boundary.
    pub fn set_selection(&mut self, anchor: usize, head: usize) {
        self.anchor = self.snap(anchor);
        self.head = self.snap(head);
    }

    /// Selects the whole text.
    pub fn select_all(&mut self) {
        self.anchor = 0;
        self.head = self.text.len();
    }

    /// Empties the buffer.
    pub fn clear(&mut self) {
        *self = Self::default();
    }

    /// Types `text` over the selection; the caret ends after it. A chip the
    /// selection touches goes whole.
    pub fn insert(&mut self, text: &str) {
        let range = self.selection();
        self.replace(range, text);
    }

    /// Puts a chip over the selection; the caret ends after it.
    pub fn insert_chip(&mut self, kind: ChipKind) {
        let range = self.selection();
        self.replace_with_chip(range, kind);
    }

    /// Replaces `range` with a chip: what an open `@` or `/` query becomes
    /// when an item of its menu is picked. The caret ends after the chip.
    pub fn replace_with_chip(&mut self, range: Range<usize>, kind: ChipKind) {
        let wire = kind.wire();
        let start = self.replace(range, &wire);
        let chip = Chip {
            range: start..start + wire.len(),
            kind,
        };
        let at = self
            .chips
            .iter()
            .position(|other| other.range.start >= chip.range.end)
            .unwrap_or(self.chips.len());
        self.chips.insert(at, chip);
    }

    /// Replaces `range` (widened to whole chips and characters) with
    /// `text`; returns where the text starts. The caret ends after it.
    pub fn replace(&mut self, range: Range<usize>, text: &str) -> usize {
        let range = self.widen(range);
        let removed = range.len();
        self.chips
            .retain(|chip| chip.range.end <= range.start || chip.range.start >= range.end);
        for chip in &mut self.chips {
            if chip.range.start >= range.end {
                chip.range.start = chip.range.start - removed + text.len();
                chip.range.end = chip.range.end - removed + text.len();
            }
        }
        self.text.replace_range(range.clone(), text);
        let caret = range.start + text.len();
        self.anchor = caret;
        self.head = caret;
        range.start
    }

    /// `Backspace`: the selection, or the character (or chip) before the
    /// caret.
    pub fn backspace(&mut self) {
        let mut range = self.selection();
        if range.is_empty() {
            range.start = self.previous(self.head);
        }
        self.replace(range, "");
    }

    /// `Delete`: the selection, or the character (or chip) after the caret.
    pub fn delete(&mut self) {
        let mut range = self.selection();
        if range.is_empty() {
            range.end = self.next(self.head);
        }
        self.replace(range, "");
    }

    /// `Left`; with `extend` (`Shift+Left`) the selection grows. Without it
    /// a selection collapses to its start.
    pub fn move_left(&mut self, extend: bool) {
        if !extend && self.anchor != self.head {
            let start = self.selection().start;
            self.anchor = start;
            self.head = start;
            return;
        }
        self.head = self.previous(self.head);
        if !extend {
            self.anchor = self.head;
        }
    }

    /// `Right`; see [`Self::move_left`].
    pub fn move_right(&mut self, extend: bool) {
        if !extend && self.anchor != self.head {
            let end = self.selection().end;
            self.anchor = end;
            self.head = end;
            return;
        }
        self.head = self.next(self.head);
        if !extend {
            self.anchor = self.head;
        }
    }

    /// The boundary before `at`: a whole chip or a whole character.
    pub fn previous(&self, at: usize) -> usize {
        let at = self.snap(at);
        if let Some(chip) = self.chips.iter().find(|chip| chip.range.end == at) {
            return chip.range.start;
        }
        previous_boundary(&self.text, at)
    }

    /// The boundary after `at`: a whole chip or a whole character.
    pub fn next(&self, at: usize) -> usize {
        let at = self.snap(at);
        if let Some(chip) = self.chips.iter().find(|chip| chip.range.start == at) {
            return chip.range.end;
        }
        next_boundary(&self.text, at)
    }

    /// The chip covering `at`, if `at` is inside one (not on its edge).
    pub fn chip_around(&self, at: usize) -> Option<&Chip> {
        self.chips
            .iter()
            .find(|chip| chip.range.start < at && at < chip.range.end)
    }

    /// `at` on the nearest boundary: past the end of the text to its end,
    /// inside a chip to the closer edge, inside a character to its start.
    fn snap(&self, at: usize) -> usize {
        let at = at.min(self.text.len());
        if let Some(chip) = self.chip_around(at) {
            return if at - chip.range.start <= chip.range.end - at {
                chip.range.start
            } else {
                chip.range.end
            };
        }
        cluster_floor(&self.text, at)
    }

    /// `range` grown to whole chips and characters.
    fn widen(&self, range: Range<usize>) -> Range<usize> {
        let len = self.text.len();
        let mut start = cluster_floor(&self.text, range.start.min(range.end).min(len));
        let mut end = cluster_ceil(&self.text, range.end.max(range.start).min(len));
        for chip in &self.chips {
            let touches = if start == end {
                chip.range.start < start && start < chip.range.end
            } else {
                chip.range.start < end && chip.range.end > start
            };
            if touches {
                start = start.min(chip.range.start);
                end = end.max(chip.range.end);
            }
        }
        start..end
    }
}

/// How far back [`previous_boundary`] looks for a place to start reading
/// characters. A cluster longer than this (hundreds of accents on one
/// letter) is split; no text a person types has one.
const LOOK_BACK: usize = 256;

/// The start of the character (as a reader sees it) that ends at or spans
/// `at`, or `at` itself at the start of the text.
pub fn previous_boundary(text: &str, at: usize) -> usize {
    let at = floor_char(text, at.min(text.len()));
    if at == 0 {
        return 0;
    }
    // Clusters never cross a line break other than CR LF, and reading from
    // a line start (or a bounded way back) keeps this cheap in long texts.
    let line = text[..at].rfind('\n').map_or(0, |i| i + 1);
    let mut start = floor_char(text, at.saturating_sub(LOOK_BACK)).max(line);
    if start == at {
        // `at` is right after a line break.
        start = line.saturating_sub(1);
        if start > 0 && text[..start].ends_with('\r') {
            start -= 1;
        }
        return floor_char(text, start);
    }
    // A bounded start may fall inside a cluster: move it to a character
    // that starts one.
    while start < at && starts_inside_cluster(text, start) {
        start = next_char(text, start);
    }
    // Flags pair their halves from the start of a run: a bounded start on
    // the second half of a pair moves past it.
    if start < at && regional_before(text, start) % 2 == 1 {
        start = next_char(text, start);
    }
    let mut boundary = start;
    loop {
        let end = cluster_end(text, boundary);
        if end >= at {
            return boundary;
        }
        boundary = end;
    }
}

/// The end of the character (as a reader sees it) that starts at `at`.
pub fn next_boundary(text: &str, at: usize) -> usize {
    let at = floor_char(text, at.min(text.len()));
    if at >= text.len() {
        return text.len();
    }
    let start = previous_boundary(text, at);
    let end = cluster_end(text, start);
    if end > at { end } else { cluster_end(text, at) }
}

/// The start of the character (as a reader sees it) that holds `at`; `at`
/// itself when it is a boundary.
pub fn cluster_floor(text: &str, at: usize) -> usize {
    let at = floor_char(text, at.min(text.len()));
    let start = previous_boundary(text, at);
    if start < at && next_boundary(text, start) > at {
        start
    } else {
        at
    }
}

/// The end of the character that holds `at`; `at` itself when it is a
/// boundary.
pub fn cluster_ceil(text: &str, at: usize) -> usize {
    let at = at.min(text.len());
    let floor = cluster_floor(text, at);
    if floor < at {
        next_boundary(text, floor)
    } else {
        at
    }
}

/// The end of the cluster that starts at `start`.
fn cluster_end(text: &str, start: usize) -> usize {
    let mut chars = text[start..].char_indices().peekable();
    let Some((_, first)) = chars.next() else {
        return start;
    };
    let mut end = start + first.len_utf8();
    if first == '\r' {
        if let Some(&(i, '\n')) = chars.peek() {
            return start + i + 1;
        }
        return end;
    }
    if first == '\n' {
        return end;
    }
    let mut previous = first;
    let mut regional = usize::from(is_regional(first));
    while let Some(&(i, c)) = chars.peek() {
        let joins = is_extend(c)
            || previous == '\u{200d}' && !c.is_whitespace()
            || (is_regional(c) && regional % 2 == 1 && is_regional(previous))
            || hangul_joins(previous, c);
        if !joins {
            break;
        }
        if is_regional(c) {
            regional += 1;
        }
        end = start + i + c.len_utf8();
        previous = c;
        chars.next();
    }
    end
}

/// Whether the character at `at` continues a cluster begun before it.
fn starts_inside_cluster(text: &str, at: usize) -> bool {
    let Some(c) = text[at..].chars().next() else {
        return false;
    };
    let before = text[..at].chars().next_back();
    is_extend(c)
        || before == Some('\u{200d}')
        || (c == '\n' && before == Some('\r'))
        || before.is_some_and(|before| hangul_joins(before, c))
}

/// Halves of flags right before `at`, when the character at `at` is one.
fn regional_before(text: &str, at: usize) -> usize {
    if !text[at..].chars().next().is_some_and(is_regional) {
        return 0;
    }
    text[..at]
        .chars()
        .rev()
        .take_while(|&c| is_regional(c))
        .count()
}

/// A Hangul jamo or syllable by how it joins.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Jamo {
    /// Leading consonant.
    L,
    /// Vowel.
    V,
    /// Trailing consonant.
    T,
    /// Syllable without a trailing consonant.
    Lv,
    /// Syllable with one.
    Lvt,
}

fn jamo(c: char) -> Option<Jamo> {
    Some(match c {
        '\u{1100}'..='\u{115F}' | '\u{A960}'..='\u{A97C}' => Jamo::L,
        '\u{1160}'..='\u{11A7}' | '\u{D7B0}'..='\u{D7C6}' => Jamo::V,
        '\u{11A8}'..='\u{11FF}' | '\u{D7CB}'..='\u{D7FB}' => Jamo::T,
        '\u{AC00}'..='\u{D7A3}' if (c as u32 - 0xAC00).is_multiple_of(28) => Jamo::Lv,
        '\u{AC00}'..='\u{D7A3}' => Jamo::Lvt,
        _ => return None,
    })
}

/// Whether `c` continues a Hangul syllable after `before` (Unicode's
/// grapheme rules GB6 to GB8).
fn hangul_joins(before: char, c: char) -> bool {
    matches!(
        (jamo(before), jamo(c)),
        (
            Some(Jamo::L),
            Some(Jamo::L | Jamo::V | Jamo::Lv | Jamo::Lvt)
        ) | (Some(Jamo::Lv | Jamo::V), Some(Jamo::V | Jamo::T))
            | (Some(Jamo::Lvt | Jamo::T), Some(Jamo::T))
    )
}

/// Marks that join the character before them: accents, variation
/// selectors, the joiner, skin tones, the keycap, emoji tags.
fn is_extend(c: char) -> bool {
    matches!(c,
        '\u{0300}'..='\u{036F}'
        | '\u{0483}'..='\u{0489}'
        | '\u{0591}'..='\u{05BD}'
        | '\u{0610}'..='\u{061A}'
        | '\u{064B}'..='\u{065F}'
        | '\u{0900}'..='\u{0903}'
        | '\u{093A}'..='\u{094F}'
        | '\u{1AB0}'..='\u{1AFF}'
        | '\u{1DC0}'..='\u{1DFF}'
        | '\u{200C}'..='\u{200D}'
        | '\u{20D0}'..='\u{20FF}'
        | '\u{FE00}'..='\u{FE0F}'
        | '\u{FE20}'..='\u{FE2F}'
        | '\u{1F3FB}'..='\u{1F3FF}'
        | '\u{E0020}'..='\u{E007F}'
        | '\u{E0100}'..='\u{E01EF}')
}

/// Halves of a flag.
fn is_regional(c: char) -> bool {
    ('\u{1F1E6}'..='\u{1F1FF}').contains(&c)
}

fn floor_char(text: &str, mut at: usize) -> usize {
    while !text.is_char_boundary(at) {
        at -= 1;
    }
    at
}

fn next_char(text: &str, at: usize) -> usize {
    text[at..]
        .chars()
        .next()
        .map_or(text.len(), |c| at + c.len_utf8())
}
