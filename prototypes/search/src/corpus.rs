//! Deterministic synthetic history: sessions of Russian and English messages,
//! code, tool calls and long tool outputs. No real data is involved.
//!
//! The vocabulary is a fixed list of common words (with Russian nouns in all
//! their case forms, so stemming matters) plus a long tail of made-up words
//! drawn by a Zipf law, so the term dictionary grows with the corpus the way a
//! real one does. Hashes, ids and numbers add the unique tokens that logs have.

use crate::doc::{Doc, days_from_civil};

/// SplitMix64: small, fast, deterministic.
pub struct Rng(u64);

impl Rng {
    pub fn new(seed: u64) -> Self {
        Self(seed ^ 0x9E37_79B9_7F4A_7C15)
    }
    pub fn next(&mut self) -> u64 {
        self.0 = self.0.wrapping_add(0x9E37_79B9_7F4A_7C15);
        let mut z = self.0;
        z = (z ^ (z >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
        z ^ (z >> 31)
    }
    pub fn below(&mut self, n: usize) -> usize {
        (self.next() % n as u64) as usize
    }
    pub fn range(&mut self, lo: usize, hi: usize) -> usize {
        lo + self.below(hi - lo + 1)
    }
    pub fn chance(&mut self, p: f64) -> bool {
        (self.next() >> 11) as f64 / (1u64 << 53) as f64 <= p
    }
    pub fn pick<'a, T>(&mut self, xs: &'a [T]) -> &'a T {
        &xs[self.below(xs.len())]
    }
    fn unit(&mut self) -> f64 {
        (self.next() >> 11) as f64 / (1u64 << 53) as f64
    }
}

/// Samples indices `0..n` with probability proportional to `1 / (i + 1)^s`.
struct Zipf {
    cdf: Vec<f64>,
}

impl Zipf {
    fn new(n: usize, s: f64) -> Self {
        let mut cdf = Vec::with_capacity(n);
        let mut acc = 0.0;
        for i in 0..n {
            acc += 1.0 / ((i + 1) as f64).powf(s);
            cdf.push(acc);
        }
        for c in &mut cdf {
            *c /= acc;
        }
        Self { cdf }
    }
    fn sample(&self, rng: &mut Rng) -> usize {
        let u = rng.unit();
        self.cdf.partition_point(|&c| c < u).min(self.cdf.len() - 1)
    }
}

/// Russian nouns: stem and the endings of their declension, so every case form
/// shows up in the corpus.
const RU_NOUNS_A: &[&str] = &[
    "ошибк",
    "сборк",
    "проверк",
    "настройк",
    "ветк",
    "задач",
    "строк",
    "папк",
    "кнопк",
    "панел",
    "сесси",
    "команд",
    "очеред",
    "запис",
    "библиотек",
    "зависимост",
    "функци",
    "переменн",
    "истори",
    "памят",
];
const ENDINGS_A: &[&str] = &["а", "и", "е", "у", "ой", "ами", "ах", "ам", ""];
const RU_NOUNS_M: &[&str] = &[
    "файл",
    "запрос",
    "тест",
    "коммит",
    "сервер",
    "индекс",
    "конфиг",
    "процесс",
    "модуль",
    "проект",
    "интерфейс",
    "движок",
    "журнал",
    "шлюз",
    "агент",
    "каталог",
    "лимит",
    "токен",
    "клиент",
    "поиск",
];
const ENDINGS_M: &[&str] = &["", "а", "у", "ом", "е", "ы", "ов", "ами", "ах"];
const RU_FORMS: &[&str] = &[
    "исходящие",
    "исходящий",
    "исходящих",
    "исходящими",
    "конфигурация",
    "конфигурации",
    "конфигурацию",
    "найден",
    "найдена",
    "найдено",
    "не",
    "и",
    "в",
    "на",
    "что",
    "это",
    "как",
    "но",
    "для",
    "по",
    "с",
    "из",
    "уже",
    "ещё",
    "теперь",
    "потом",
    "сначала",
    "можно",
    "нужно",
    "надо",
    "сделал",
    "сделала",
    "исправил",
    "проверил",
    "запустил",
    "упал",
    "упала",
    "работает",
    "не работает",
    "падает",
    "собирается",
    "посмотри",
    "добавь",
    "убери",
    "почему",
    "где",
    "когда",
    "после",
    "перед",
    "без",
    "через",
    "все",
    "всё",
    "один",
    "два",
    "три",
    "новый",
    "новая",
    "новое",
    "старый",
    "длинный",
    "короткий",
    "быстрый",
    "медленный",
    "русский",
    "английский",
    "главный",
    "последний",
    "первый",
    "пустой",
    "лишний",
    "решён",
    "решена",
];
const EN_WORDS: &[&str] = &[
    "the",
    "a",
    "to",
    "of",
    "and",
    "in",
    "is",
    "it",
    "for",
    "that",
    "this",
    "with",
    "on",
    "not",
    "be",
    "error",
    "test",
    "file",
    "build",
    "run",
    "fix",
    "add",
    "remove",
    "update",
    "check",
    "session",
    "window",
    "engine",
    "index",
    "query",
    "search",
    "result",
    "value",
    "type",
    "function",
    "return",
    "struct",
    "field",
    "async",
    "await",
    "thread",
    "lock",
    "memory",
    "budget",
    "measure",
    "commit",
    "branch",
    "merge",
    "push",
    "deploy",
    "permission",
    "denied",
    "failed",
    "passed",
    "warning",
    "unused",
    "variable",
    "mismatched",
    "types",
    "expected",
    "found",
    "deserialize",
    "deserializer",
    "deserialization",
    "serialize",
    "config",
    "configuration",
    "path",
    "directory",
    "missing",
    "timeout",
    "retry",
    "should",
    "would",
    "could",
    "because",
    "when",
    "then",
];
/// Fixed identifiers, paths and phrases the benchmark queries look for.
const IDENTS: &[&str] = &[
    "parse_transcript_line",
    "SessionManager",
    "SessionManager::new",
    "read_window_tail",
    "OutboxEntry",
    "navak_fold",
    "TranscriptMeta",
    "handle_request",
    "EngineConfig",
    "spawn_blocking",
    "HashMap",
    "Vec<String>",
    "crates/navak-store/src/lib.rs",
    "crates/navak-engine/src/main.rs",
    "src/components/Composer.tsx",
    "Cargo.toml",
    "package.json",
    "C:\\Projects\\demo\\src\\app.rs",
];
const ID_PARTS: &[&str] = &[
    "parse", "read", "write", "load", "save", "open", "close", "session", "window", "engine",
    "store", "line", "file", "path", "config", "state", "event", "message", "request", "reply",
    "tool", "agent", "queue", "entry", "index", "search", "query", "result", "error", "handle",
    "build", "spawn", "task", "timer", "budget", "token",
];
const TOOLS: &[&str] = &[
    "Bash", "Read", "Edit", "Write", "Grep", "Glob", "WebFetch", "Task",
];
const PROJECT_NAMES: &[&str] = &[
    "alpha", "bravo", "charlie", "delta", "echo", "foxtrot", "golf", "hotel", "india", "juliet",
    "kilo", "lima",
];

/// Vocabulary and samplers shared by one generator.
pub struct Gen {
    rng: Rng,
    ru_vocab: Vec<String>,
    ru_zipf: Zipf,
    en_vocab: Vec<String>,
    en_zipf: Zipf,
    id_zipf: Zipf,
    ids: Vec<String>,
    session_no: u64,
}

fn pseudo_word(rng: &mut Rng, syll: &[&str]) -> String {
    let n = rng.range(2, 4);
    (0..n).map(|_| *rng.pick(syll)).collect()
}

impl Gen {
    pub fn new(seed: u64) -> Self {
        let mut rng = Rng::new(seed);
        let ru_syll = [
            "ка", "ра", "то", "ни", "ло", "ве", "ст", "про", "пере", "за", "ти", "му", "ре", "ко",
            "ли", "на", "по", "сть", "ние", "ова", "ель", "ск", "ий", "ая",
        ];
        let en_syll = [
            "ka", "ro", "ti", "en", "al", "or", "ex", "pre", "con", "de", "st", "ing", "er", "ion",
            "ly", "ab", "um", "ver", "tra", "mi",
        ];
        let mut ru_vocab: Vec<String> = Vec::new();
        for s in RU_NOUNS_A {
            for e in ENDINGS_A {
                ru_vocab.push(format!("{s}{e}"));
            }
        }
        for s in RU_NOUNS_M {
            for e in ENDINGS_M {
                ru_vocab.push(format!("{s}{e}"));
            }
        }
        ru_vocab.extend(RU_FORMS.iter().map(|s| s.to_string()));
        // Interleave the fixed words with the head of the long tail so common
        // made-up words compete with real ones, then append the rest of the tail.
        let head = ru_vocab.len();
        for _ in 0..150_000 {
            let w = pseudo_word(&mut rng, &ru_syll);
            ru_vocab.push(w);
        }
        shuffle_head(&mut ru_vocab, head * 2, &mut rng);
        let mut en_vocab: Vec<String> = EN_WORDS.iter().map(|s| s.to_string()).collect();
        let head = en_vocab.len();
        for _ in 0..100_000 {
            en_vocab.push(pseudo_word(&mut rng, &en_syll));
        }
        shuffle_head(&mut en_vocab, head * 2, &mut rng);
        let mut ids: Vec<String> = IDENTS.iter().map(|s| s.to_string()).collect();
        for i in 0..20_000 {
            let a = *rng.pick(ID_PARTS);
            let b = *rng.pick(ID_PARTS);
            ids.push(if i % 2 == 0 {
                format!("{a}_{b}")
            } else {
                format!("{}{}", cap(a), cap(b))
            });
        }
        Self {
            ru_zipf: Zipf::new(ru_vocab.len(), 1.05),
            en_zipf: Zipf::new(en_vocab.len(), 1.05),
            id_zipf: Zipf::new(ids.len(), 1.0),
            rng,
            ru_vocab,
            en_vocab,
            ids,
            session_no: 0,
        }
    }

    fn sentence(&mut self, ru: bool) -> String {
        let n = self.rng.range(5, 18);
        let mut s = String::new();
        for i in 0..n {
            if i > 0 {
                s.push(' ');
            }
            if self.rng.chance(0.06) {
                let id = self.id_zipf.sample(&mut self.rng);
                s.push('`');
                s.push_str(&self.ids[id]);
                s.push('`');
                continue;
            }
            let w = if ru {
                &self.ru_vocab[self.ru_zipf.sample(&mut self.rng)]
            } else {
                &self.en_vocab[self.en_zipf.sample(&mut self.rng)]
            };
            if i == 0 {
                s.push_str(&cap(w));
            } else {
                s.push_str(w);
            }
        }
        // Planted phrases for the phrase queries, at a known low rate.
        if self.rng.chance(0.01) {
            s.push_str(if ru {
                ", файл не найден"
            } else {
                ": permission denied"
            });
        }
        s.push('.');
        s
    }

    fn prose(&mut self, lo: usize, hi: usize) -> String {
        let ru = self.rng.chance(0.65);
        let n = self.rng.range(lo, hi);
        (0..n)
            .map(|_| self.sentence(ru))
            .collect::<Vec<_>>()
            .join(" ")
    }

    fn ident(&mut self) -> String {
        let i = self.id_zipf.sample(&mut self.rng);
        self.ids[i].clone()
    }

    fn code_line(&mut self) -> String {
        let a = self.ident();
        let b = self.ident();
        match self.rng.below(6) {
            0 => format!(
                "    let {} = {}(&{})?;",
                a.to_lowercase(),
                b,
                self.rng.below(1000)
            ),
            1 => format!(
                "pub fn {}(input: &str) -> Result<{}, Error> {{",
                a.to_lowercase(),
                b
            ),
            2 => format!("    // {}", self.sentence(false)),
            3 => format!("use crate::{}::{};", a.to_lowercase(), b),
            4 => format!(
                "        self.{}.insert({:#x}, {});",
                a.to_lowercase(),
                self.rng.next() >> 40,
                b
            ),
            _ => "    }".to_owned(),
        }
    }

    fn log_line(&mut self) -> String {
        let id = self.ident();
        match self.rng.below(8) {
            0 => format!(
                "   Compiling {} v0.{}.{}",
                id.to_lowercase(),
                self.rng.below(30),
                self.rng.below(10)
            ),
            1 => format!(
                "error[E0{}]: mismatched types\n  --> src/{}.rs:{}:{}",
                self.rng.range(100, 799),
                id.to_lowercase(),
                self.rng.range(1, 900),
                self.rng.range(1, 80)
            ),
            2 => format!(
                "test {}::tests::{} ... ok",
                id.to_lowercase(),
                self.ident().to_lowercase()
            ),
            3 => format!("warning: unused variable: `{}`", id.to_lowercase()),
            4 => format!(
                "2026-{:02}-{:02}T{:02}:{:02}:{:02}Z INFO {} id={:016x}",
                self.rng.range(1, 12),
                self.rng.range(1, 28),
                self.rng.below(24),
                self.rng.below(60),
                self.rng.below(60),
                self.sentence(false),
                self.rng.next()
            ),
            5 => format!(
                "{:08x}-{:04x}-{:04x} {}",
                self.rng.next() as u32,
                self.rng.below(65536),
                self.rng.below(65536),
                id
            ),
            6 => format!(
                "-rw-r--r-- 1 user {:>8} Dec {:>2} {}",
                self.rng.below(1 << 20),
                self.rng.range(1, 31),
                id
            ),
            _ => {
                let ru = self.rng.chance(0.3);
                self.sentence(ru)
            }
        }
    }

    fn tool_call(&mut self, tool: &str) -> String {
        match tool {
            "Bash" => {
                let c = [
                    "cargo test -p",
                    "cargo build --release -p",
                    "git status",
                    "git diff",
                    "rg -n",
                    "just check",
                ];
                format!(
                    "{{\"command\":\"{} {}\"}}",
                    self.rng.pick(&c),
                    self.ident().to_lowercase()
                )
            }
            "Read" | "Edit" | "Write" => {
                format!(
                    "{{\"file_path\":\"crates/{}/src/{}.rs\"}}",
                    self.ident().to_lowercase(),
                    self.ident().to_lowercase()
                )
            }
            "Grep" | "Glob" => format!("{{\"pattern\":\"{}\"}}", self.ident()),
            _ => format!("{{\"prompt\":\"{}\"}}", self.prose(1, 3)),
        }
    }

    fn tool_output(&mut self, tool: &str) -> String {
        // Log-normal-ish length: most outputs are short, a few are huge.
        let lines = (self.rng.unit().powi(3) * 600.0) as usize + 3;
        let mut out = String::new();
        for _ in 0..lines {
            let l = if tool == "Read" || tool == "Edit" {
                self.code_line()
            } else {
                self.log_line()
            };
            out.push_str(&l);
            out.push('\n');
        }
        out
    }

    /// One whole session; `text_bytes` grows by the size of its texts.
    pub fn session(&mut self, mut emit: impl FnMut(Doc)) {
        self.session_no += 1;
        let project = format!("C:\\Projects\\{}", self.rng.pick(PROJECT_NAMES));
        let session = format!("{:016x}{:016x}", self.rng.next(), self.session_no);
        // 2025-01-01 .. 2026-12-01
        let start = days_from_civil(2025, 1, 1) * 86_400;
        let span = (days_from_civil(2026, 12, 1) - days_from_civil(2025, 1, 1)) * 86_400;
        let mut ts = start + (self.rng.next() % span as u64) as i64;
        let turns = self.rng.range(5, 80);
        let mut push = |role: &str, tool: &str, text: String, ts: i64| {
            emit(Doc {
                project: project.clone(),
                session: session.clone(),
                ts,
                role: role.into(),
                tool: tool.into(),
                text,
            })
        };
        for _ in 0..turns {
            ts += self.rng.range(20, 600) as i64;
            let u = self.prose(1, 4);
            push("user", "", u, ts);
            let calls = self.rng.range(0, 5);
            for _ in 0..calls {
                let tool = *self.rng.pick(TOOLS);
                ts += self.rng.range(1, 30) as i64;
                let c = self.tool_call(tool);
                push("tool_use", tool, c, ts);
                let o = self.tool_output(tool);
                push("tool_result", tool, o, ts);
            }
            ts += self.rng.range(1, 30) as i64;
            let mut a = self.prose(2, 10);
            if self.rng.chance(0.3) {
                a.push_str("\n```rust\n");
                for _ in 0..self.rng.range(3, 30) {
                    let l = self.code_line();
                    a.push_str(&l);
                    a.push('\n');
                }
                a.push_str("```\n");
            }
            push("assistant", "", a, ts);
        }
    }
}

fn shuffle_head(v: &mut [String], n: usize, rng: &mut Rng) {
    let n = n.min(v.len());
    for i in (1..n).rev() {
        let j = rng.below(i + 1);
        v.swap(i, j);
    }
}

fn cap(s: &str) -> String {
    let mut c = s.chars();
    match c.next() {
        Some(f) => f.to_uppercase().chain(c).collect(),
        None => String::new(),
    }
}
