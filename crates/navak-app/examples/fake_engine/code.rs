//! Code-rich transcripts for `--feed-code 1`: every answer carries a code
//! block of 50 to 200 lines in one of fourteen languages (an answer is every
//! fifth row), one answer in the middle carries a 2,000-line block, and the
//! five tool calls of a turn go round every kind of tool card, failures
//! included.

use serde_json::{Value, json};

/// Fence languages, in turn.
const LANGUAGES: [&str; 14] = [
    "rust",
    "typescript",
    "python",
    "json",
    "toml",
    "yaml",
    "bash",
    "powershell",
    "go",
    "sql",
    "diff",
    "html",
    "css",
    "markdown",
];

/// One sample per language, repeated to the length asked for.
fn sample(lang: &str) -> &'static str {
    match lang {
        "rust" => {
            "/// Keeps the newest first.\npub fn sort(items: &mut [Item]) -> usize {\n    let mut moved = 0;\n    for (i, item) in items.iter_mut().enumerate() {\n        if item.at > 1_764_700_000 { moved += i; }\n    }\n    moved // done\n}\n"
        }
        "typescript" => {
            "export interface Session { id: string; title: string }\n// Newest first.\nexport async function load(url: string): Promise<Session[]> {\n  const res = await fetch(`${url}?limit=50`);\n  return (await res.json()) as Session[];\n}\n"
        }
        "python" => {
            "def load(path: str, limit: int = 50) -> list[dict]:\n    \"\"\"Read the newest rows.\"\"\"\n    with open(path) as f:\n        return [row for row in f][:limit]  # cut\n"
        }
        "json" => {
            "{\n  \"name\": \"navak\",\n  \"rows\": 10000,\n  \"live\": true,\n  \"tags\": [\"feed\", null]\n},\n"
        }
        "toml" => {
            "[package]\nname = \"navak-app\" # the window\nversion = \"0.4.0\"\nlto = true\nrows = 10_000\n\n"
        }
        "yaml" => {
            "jobs:\n  check:\n    runs-on: windows-latest  # 2025\n    steps:\n      - run: just check\n"
        }
        "bash" => {
            "#!/usr/bin/env bash\nset -euo pipefail\nfor f in crates/*/Cargo.toml; do\n  echo \"checking $f\" && cargo check --manifest-path \"$f\"\ndone\n"
        }
        "powershell" => {
            "# Measure the window\n$app = Start-Process -FilePath $Exe -PassThru\nif ($app.WorkingSet64 -gt 150MB) { Write-Warning \"over budget\" }\nGet-ChildItem -Path $env:TEMP | Remove-Item -Force\n"
        }
        "go" => {
            "package feed\n\n// Load reads the newest page.\nfunc Load(path string, limit int) ([]Row, error) {\n\trows := make([]Row, 0, limit)\n\treturn rows, nil\n}\n"
        }
        "sql" => {
            "-- newest sessions first\nSELECT id, title, updated_at\nFROM sessions\nWHERE archived = FALSE AND rows > 100\nORDER BY updated_at DESC LIMIT 50;\n"
        }
        "diff" => {
            "@@ -39,7 +39,8 @@ fn header()\n-    h_flex().gap_2().child(self.name.clone())\n+    h_flex().gap_2().child(self.summary.clone())\n+        .child(self.time())\n     .into_any_element()\n"
        }
        "html" => {
            "<section class=\"feed\">\n  <h3>Что сделано</h3>\n  <pre><code class=\"rust\">fn main() {}</code></pre>\n</section>\n"
        }
        "css" => {
            ".code {\n  border-radius: 8px;\n  background: #151518; /* inset */\n  font: 12.5px/18px Consolas, monospace;\n}\n"
        }
        _ => "### Шаг\n\n- пункт с `кодом`\n- **жирный** и *курсив*\n\n> цитата\n",
    }
}

/// `lines` lines of `lang`.
pub(crate) fn block(lang: &str, lines: usize) -> String {
    let piece = sample(lang);
    let mut code = String::new();
    for line in piece.lines().cycle().take(lines) {
        code.push_str(line);
        code.push('\n');
    }
    code
}

/// The answer text of answer `which` (0 or 1) of turn `n`; `huge` puts the
/// 2,000-line block in.
pub(crate) fn answer(n: usize, which: usize, huge: bool) -> String {
    let lang = LANGUAGES[(2 * n + which) % LANGUAGES.len()];
    let lines = if huge {
        2000
    } else {
        50 + (n * 37 + which * 53) % 151
    };
    let lang = if huge { "rust" } else { lang };
    if which == 1 {
        // The closing answer of a turn reads the way an agent reports: a
        // heading, a paragraph with code in it, a list and a short block.
        return format!(
            "### Повтор с нарастающей паузой\n\nОшибка была в том, что `send_order` отдавал первый же ответ 5xx наверх. Теперь запрос уходит через `send_with_retry`:\n\n- не больше `MAX_ATTEMPTS = 4` попыток;\n- пауза растёт вдвое, от 200 мс до потолка в 5 с;\n- ответы 4xx не повторяются, ошибка сразу уходит в `SendError`.\n\n```{lang}\n{}```\n",
            block(lang, 12)
        );
    }
    format!(
        "Вот {lang}, {lines} строк — проверь подсветку и сворачивание.\n\n```{lang}\n{}```\n\nДальше — карточки.",
        block(lang, lines)
    )
}

/// Numbered lines as `Read` prints them.
fn numbered(code: &str, first: usize) -> String {
    code.lines()
        .enumerate()
        .map(|(i, line)| format!("{:>6}\u{2192}{line}\n", first + i))
        .collect()
}

/// Call `call` (0 to 4) of turn `n`: tool name, arguments, output, failed.
pub(crate) fn tool(n: usize, call: usize) -> (&'static str, Value, String, bool) {
    match (call, n % 4) {
        (0, _) => (
            "Read",
            json!({ "file_path": "C:\\work\\navak\\crates\\navak-app\\src\\feed\\mod.rs", "offset": 120, "limit": 60 }),
            numbered(&block("rust", 60), 120),
            false,
        ),
        (1, 0 | 1) => (
            "Edit",
            json!({
                "file_path": "crates/navak-app/src/feed/tool_card.rs",
                "old_string": "h_flex().gap_2().child(self.name.clone())\n",
                "new_string": "h_flex().gap_2().child(self.summary.clone())\n.child(self.time())\n",
            }),
            "The file was updated.".to_owned(),
            false,
        ),
        (1, _) => (
            "Write",
            json!({ "file_path": "scripts/measure.ps1", "content": block("powershell", 12) }),
            "File created successfully.".to_owned(),
            false,
        ),
        (2, 3) => (
            "PowerShell",
            json!({ "command": "Get-ChildItem -Recurse crates | Measure-Object", "description": "Count the files" }),
            "Exit code 1\nGet-ChildItem: Access to the path is denied.".to_owned(),
            true,
        ),
        (2, _) => (
            "Bash",
            json!({ "command": "cargo test -p navak-app feed", "description": "Run the feed tests" }),
            (0..12)
                .map(|i| format!("test feed::case_{i:04} ... ok\n"))
                .collect::<String>()
                + "test result: ok. 12 passed; 0 failed",
            false,
        ),
        (3, _) => (
            "Grep",
            json!({ "pattern": "remeasure_items", "output_mode": "content", "-n": true }),
            "crates/navak-app/src/feed_view/mod.rs:503:                self.list_state.remeasure_items(index..index + 1);\ncrates/navak-app/src/feed_view/mod.rs:512:                        self.list_state.remeasure_items(index..index + 1);\ndocs/DECISIONS.md:1026:  markdown на строку (`TextSlots::sync`)".to_owned(),
            false,
        ),
        (_, 0) => (
            "Task",
            json!({ "description": "Ревью диффа", "subagent_type": "code-reviewer", "prompt": "…" }),
            "Два замечания: нет теста на ровно 40 строк, флаг `expanded` не переживает перезапуск.".to_owned(),
            false,
        ),
        (_, 1) => (
            "WebFetch",
            json!({ "url": "https://docs.rs/syntect/5.3.0/syntect/", "prompt": "What does parse_line return?" }),
            "parse_line returns the scope operations of one line.".to_owned(),
            false,
        ),
        (_, 2) => (
            "mcp__github__get_issue",
            json!({ "owner": "navak", "repo": "navak", "issue_number": 42 }),
            "{\"title\": \"Feed: code blocks\", \"state\": \"open\"}".to_owned(),
            false,
        ),
        _ => (
            "TodoWrite",
            json!({ "todos": [
                { "content": "Подсветка в фоне", "status": "completed" },
                { "content": "Карточки по видам", "status": "in_progress" },
            ] }),
            "Todos have been modified successfully.".to_owned(),
            false,
        ),
    }
}
