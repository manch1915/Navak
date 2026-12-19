//! Deterministic synthetic transcript and session data.
//!
//! The generator uses its own splitmix64 so that the same seed yields the same
//! data on every machine and every build, without pulling in a `rand` crate.

use gpui_kit::SharedString;

/// Small deterministic PRNG (splitmix64).
pub struct Rng(u64);

impl Rng {
    pub fn new(seed: u64) -> Self {
        Self(seed)
    }

    pub fn next_u64(&mut self) -> u64 {
        self.0 = self.0.wrapping_add(0x9E37_79B9_7F4A_7C15);
        let mut z = self.0;
        z = (z ^ (z >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
        z ^ (z >> 31)
    }

    /// Uniform integer in `lo..=hi`.
    pub fn range(&mut self, lo: usize, hi: usize) -> usize {
        let span = (hi - lo + 1) as u64;
        lo + (self.next_u64() % span) as usize
    }

    pub fn pick<'a, T>(&mut self, items: &'a [T]) -> &'a T {
        &items[self.range(0, items.len() - 1)]
    }

    /// True with probability `percent` / 100.
    pub fn chance(&mut self, percent: usize) -> bool {
        self.range(0, 99) < percent
    }
}

/// What a transcript row represents.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum MessageKind {
    User,
    Assistant,
    Tool,
}

/// One transcript row.
pub struct Message {
    pub id: u64,
    pub kind: MessageKind,
    /// Plain text for user rows, Markdown for assistant rows, one-line
    /// summary for tool rows.
    pub body: SharedString,
    /// Tool output shown when a tool card is expanded.
    pub detail: SharedString,
}

/// Session state shown by the sidebar glyph.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SessionStatus {
    Waiting,
    Running,
    Queued,
    Sleeping,
    Failed,
}

/// One sidebar row.
pub struct Session {
    pub id: u64,
    pub title: SharedString,
    pub status: SessionStatus,
}

const WORDS_RU: &[&str] = &[
    "сессия",
    "движок",
    "память",
    "окно",
    "лента",
    "сообщение",
    "проверка",
    "сборка",
    "задача",
    "очередь",
    "профиль",
    "шлюз",
    "ответ",
    "запрос",
    "файл",
    "изменение",
    "тест",
    "ошибка",
    "прокрутка",
    "кадр",
    "быстро",
    "сначала",
    "потом",
    "нужно",
    "можно",
    "проект",
    "настройка",
    "поле",
    "ввод",
    "список",
];

const WORDS_EN: &[&str] = &[
    "session", "engine", "memory", "window", "render", "frame", "scroll", "build", "cargo", "test",
    "queue", "gateway", "profile", "request", "response", "virtual", "list", "layout", "markdown",
    "theme", "focus", "input", "token", "budget", "latency",
];

const IDENTS: &[&str] = &[
    "SessionId",
    "spawn_blocking",
    "Cargo.toml",
    "--release",
    "tokio::select!",
    "Arc<Mutex<_>>",
    "navak-engine",
    "Get-Process",
    "PLAN.md",
    "cx.notify()",
    "ListState",
    "OnceLock",
];

const SESSION_PREFIX: &[&str] = &[
    "Починить",
    "Fix",
    "Добавить",
    "Add",
    "Ревью",
    "Review",
    "Обновить",
    "Refactor",
    "Разобрать",
    "Investigate",
];

fn sentence(rng: &mut Rng, min: usize, max: usize) -> String {
    let n = rng.range(min, max);
    let mut out = String::new();
    for i in 0..n {
        if i > 0 {
            out.push(' ');
        }
        let word = match rng.range(0, 9) {
            0..=5 => *rng.pick(WORDS_RU),
            6..=8 => *rng.pick(WORDS_EN),
            _ => *rng.pick(IDENTS),
        };
        if i == 0 {
            let mut chars = word.chars();
            if let Some(first) = chars.next() {
                out.extend(first.to_uppercase());
                out.push_str(chars.as_str());
            }
        } else {
            out.push_str(word);
        }
    }
    out.push('.');
    out
}

fn paragraph(rng: &mut Rng, sentences: usize) -> String {
    let mut out = String::new();
    for i in 0..sentences {
        if i > 0 {
            out.push(' ');
        }
        out.push_str(&sentence(rng, 5, 16));
    }
    out
}

fn inline_code_paragraph(rng: &mut Rng) -> String {
    format!(
        "{} Смотри `{}` и `{}`, затем **{}** — {}",
        sentence(rng, 4, 10),
        rng.pick(IDENTS),
        rng.pick(IDENTS),
        rng.pick(WORDS_EN),
        sentence(rng, 4, 12)
    )
}

/// A fenced code block of `lines` lines in one of several languages.
pub fn code_block(rng: &mut Rng, lines: usize) -> String {
    let lang = *rng.pick(&["rust", "python", "bash", "typescript", "json"]);
    let mut out = format!("```{lang}\n");
    for i in 0..lines {
        let ident = rng.pick(WORDS_EN);
        let line = match lang {
            "rust" => match i % 5 {
                0 => format!("fn {ident}_{i}(input: &str) -> Result<usize, Error> {{"),
                1 => format!("    let {ident} = input.len() * {};", rng.range(1, 99)),
                2 => format!("    // {}", sentence(rng, 3, 7)),
                3 => format!("    Ok({ident})"),
                _ => "}".to_string(),
            },
            "python" => match i % 4 {
                0 => format!("def {ident}_{i}(value):"),
                1 => format!("    # {}", sentence(rng, 3, 7)),
                2 => format!("    result = value * {}", rng.range(1, 99)),
                _ => "    return result".to_string(),
            },
            "bash" => format!(
                "cargo {} -p navak-{} -j 3  # {}",
                rng.pick(&["build", "test", "clippy"]),
                ident,
                rng.pick(WORDS_RU)
            ),
            "typescript" => match i % 3 {
                0 => format!("export function {ident}{i}(x: number): number {{"),
                1 => format!(
                    "  return x * {}; // {}",
                    rng.range(1, 99),
                    rng.pick(WORDS_RU)
                ),
                _ => "}".to_string(),
            },
            _ => format!(
                "  {{ \"{ident}\": {}, \"note\": \"{}\" }},",
                rng.range(0, 9999),
                rng.pick(WORDS_RU)
            ),
        };
        out.push_str(&line);
        out.push('\n');
    }
    out.push_str("```");
    out
}

fn assistant_markdown(rng: &mut Rng) -> String {
    let mut blocks: Vec<String> = Vec::new();
    if rng.chance(35) {
        blocks.push(format!("## {}", sentence(rng, 2, 5).trim_end_matches('.')));
    }
    let sentences = rng.range(1, 3);
    blocks.push(paragraph(rng, sentences));
    if rng.chance(50) {
        let items = rng.range(2, 6);
        let mut list = String::new();
        for i in 0..items {
            if i > 0 {
                list.push('\n');
            }
            if rng.chance(50) {
                list.push_str(&format!("- {}", sentence(rng, 3, 10)));
            } else {
                list.push_str(&format!("- `{}` {}", rng.pick(IDENTS), sentence(rng, 3, 8)));
            }
        }
        blocks.push(list);
    }
    if rng.chance(60) {
        blocks.push(inline_code_paragraph(rng));
    }
    if rng.chance(45) {
        // Mostly short blocks, sometimes long ones (up to 80 lines).
        let lines = if rng.chance(80) {
            rng.range(5, 20)
        } else {
            rng.range(21, 80)
        };
        blocks.push(code_block(rng, lines));
    }
    if rng.chance(30) {
        blocks.push(paragraph(rng, 1));
    }
    blocks.join("\n\n")
}

fn tool_row(rng: &mut Rng) -> (String, String) {
    let verb = *rng.pick(&["Read", "Edit", "Bash", "Grep", "Write", "Glob"]);
    let target = format!(
        "crates/navak-{}/src/{}.rs",
        rng.pick(WORDS_EN),
        rng.pick(WORDS_EN)
    );
    let summary = format!("{verb} {target} — {} строк", rng.range(1, 400));
    let lines = rng.range(5, 30);
    let detail = code_block(rng, lines);
    (summary, detail)
}

/// Build `count` transcript rows from `seed`.
pub fn messages(count: usize, seed: u64) -> Vec<Message> {
    let mut rng = Rng::new(seed);
    (0..count)
        .map(|i| {
            let id = i as u64;
            let roll = rng.range(0, 99);
            if roll < 30 {
                let body = if rng.chance(70) {
                    sentence(&mut rng, 3, 14)
                } else {
                    let sentences = rng.range(3, 9);
                    paragraph(&mut rng, sentences)
                };
                Message {
                    id,
                    kind: MessageKind::User,
                    body: body.into(),
                    detail: SharedString::default(),
                }
            } else if roll < 75 {
                Message {
                    id,
                    kind: MessageKind::Assistant,
                    body: assistant_markdown(&mut rng).into(),
                    detail: SharedString::default(),
                }
            } else {
                let (summary, detail) = tool_row(&mut rng);
                Message {
                    id,
                    kind: MessageKind::Tool,
                    body: summary.into(),
                    detail: detail.into(),
                }
            }
        })
        .collect()
}

/// Build `count` sidebar sessions from `seed`.
pub fn sessions(count: usize, seed: u64) -> Vec<Session> {
    let mut rng = Rng::new(seed ^ 0x5E55_1015);
    (0..count)
        .map(|i| {
            let status = match rng.range(0, 99) {
                0..=7 => SessionStatus::Waiting,
                8..=14 => SessionStatus::Running,
                15..=19 => SessionStatus::Queued,
                20..=96 => SessionStatus::Sleeping,
                _ => SessionStatus::Failed,
            };
            let title = format!(
                "{} {} {} #{i}",
                rng.pick(SESSION_PREFIX),
                rng.pick(WORDS_RU),
                rng.pick(WORDS_EN)
            );
            Session {
                id: i as u64,
                title: title.into(),
                status,
            }
        })
        .collect()
}

/// Text appended per tick in streaming mode: words with occasional
/// paragraph breaks and inline code, so the parser sees real Markdown.
pub fn stream_chunk(rng: &mut Rng) -> String {
    match rng.range(0, 19) {
        0 => "\n\n".to_string(),
        1 => format!(" `{}`", rng.pick(IDENTS)),
        _ => {
            let word = if rng.chance(65) {
                *rng.pick(WORDS_RU)
            } else {
                *rng.pick(WORDS_EN)
            };
            format!(" {word}")
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn same_seed_gives_same_data() {
        let a = messages(200, 7);
        let b = messages(200, 7);
        assert!(
            a.iter()
                .zip(&b)
                .all(|(x, y)| x.body == y.body && x.kind == y.kind)
        );
    }

    #[test]
    fn mix_contains_every_kind_and_code() {
        let all = messages(2_000, 1);
        for kind in [MessageKind::User, MessageKind::Assistant, MessageKind::Tool] {
            assert!(all.iter().any(|m| m.kind == kind));
        }
        assert!(all.iter().any(|m| m.body.contains("```rust")));
        assert!(
            all.iter()
                .any(|m| m.body.chars().any(|c| ('а'..='я').contains(&c)))
        );
    }
}
