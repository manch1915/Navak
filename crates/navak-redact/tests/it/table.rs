//! Table of texts and what must be masked in them, false positives included.

use crate::common;

use common::*;

struct Row {
    name: &'static str,
    text: String,
    /// Rule ids of the masked spans, in order; empty means the text stays as it is.
    ids: Vec<&'static str>,
    /// Values that must not be left in the output.
    secrets: Vec<String>,
    /// Exact values known to the caller.
    known: Vec<String>,
}

fn hit(name: &'static str, text: String, ids: &[&'static str], secrets: &[&str]) -> Row {
    Row {
        name,
        text,
        ids: ids.to_vec(),
        secrets: secrets.iter().map(|s| (*s).to_owned()).collect(),
        known: Vec::new(),
    }
}

fn clean(name: &'static str, text: String) -> Row {
    Row {
        name,
        text,
        ids: Vec::new(),
        secrets: Vec::new(),
        known: Vec::new(),
    }
}

#[allow(clippy::too_many_lines)]
fn rows() -> Vec<Row> {
    let mut rows = Vec::new();

    let token = format!("skr1_{}", rnd(91, 64, HEX));
    rows.push(hit(
        "provider relay",
        format!("using {token}"),
        &["navak-relay-token"],
        &[&token],
    ));

    // OpenAI and Anthropic.
    let k = cat(&["sk-", &rnd(1, 48, ALNUM)]);
    rows.push(hit(
        "openai legacy key",
        format!("use {k} here"),
        &["openai-api-key"],
        &[&k],
    ));
    let k = cat(&["sk-", "proj-", &rnd(2, 120, URLSAFE)]);
    rows.push(hit(
        "openai project key",
        format!("key: {k}"),
        &["openai-api-key"],
        &[&k],
    ));
    let k = cat(&["sk-", "svcacct-", &rnd(3, 80, URLSAFE)]);
    rows.push(hit(
        "openai key in env line",
        format!("OPENAI_API_KEY={k}\n"),
        &["openai-api-key"],
        &[&k],
    ));
    let k = cat(&["sk-", "ant-", "api03-", &rnd(4, 93, URLSAFE), "AA"]);
    rows.push(hit(
        "anthropic key",
        k.clone(),
        &["anthropic-api-key"],
        &[&k],
    ));
    let k = cat(&["sk-", "ant-", "admin01-", &rnd(5, 90, URLSAFE)]);
    rows.push(hit(
        "anthropic admin key in header",
        format!("x-api-key: {k}"),
        &["anthropic-api-key"],
        &[&k],
    ));

    // GitHub.
    for (seed, prefix) in [
        (10, "ghp"),
        (11, "gho"),
        (12, "ghu"),
        (13, "ghs"),
        (14, "ghr"),
    ] {
        let k = cat(&[prefix, "_", &rnd(seed, 36, ALNUM)]);
        rows.push(hit(
            "github token prefixes",
            format!("git token {k}."),
            &["github-token"],
            &[&k],
        ));
    }
    let k = cat(&[
        "github",
        "_pat_",
        &rnd(15, 22, ALNUM),
        "_",
        &rnd(16, 59, ALNUM),
    ]);
    rows.push(hit(
        "github fine-grained",
        format!("GH={k}"),
        &["github-fine-grained-token"],
        &[&k],
    ));
    let k = cat(&["gh", "p_", &rnd(17, 36, ALNUM)]);
    rows.push(hit(
        "github token with cyrillic around",
        format!("Вот мой токен: {k}, не публикуй его."),
        &["github-token"],
        &[&k],
    ));
    let k = cat(&["gh", "s_", &rnd(18, 36, ALNUM)]);
    rows.push(hit(
        "github token in json",
        format!("{{\"token\":\"{k}\",\"expires_at\":null}}"),
        &["github-token"],
        &[&k],
    ));
    let k = cat(&["gh", "p_", &rnd(19, 36, ALNUM)]);
    rows.push(hit(
        "github token in remote url",
        format!("https://x-access-token:{k}@github.com/org/repo.git"),
        &["github-token"],
        &[&k],
    ));

    // GitLab.
    let k = cat(&["gl", "pat-", &rnd(20, 20, URLSAFE)]);
    rows.push(hit(
        "gitlab personal token",
        format!("PRIVATE-TOKEN: {k}"),
        &["gitlab-token"],
        &[&k],
    ));
    let k = cat(&["gl", "rt-", &rnd(21, 28, URLSAFE)]);
    rows.push(hit(
        "gitlab runner token",
        format!("token = \"{k}\""),
        &["gitlab-token"],
        &[&k],
    ));

    // AWS.
    let k = cat(&["AK", "IA", &rnd(22, 16, BASE32)]);
    rows.push(hit(
        "aws key id",
        format!("aws_access_key_id = {k}"),
        &["aws-access-key-id"],
        &[&k],
    ));
    let k = rnd(23, 40, BASE64);
    rows.push(hit(
        "aws secret key",
        format!("aws_secret_access_key = {k}\n"),
        &["aws-secret-access-key"],
        &[&k],
    ));
    let k = cat(&["AS", "IA", &rnd(24, 16, BASE32)]);
    rows.push(hit(
        "aws session key id",
        format!("[{k}]"),
        &["aws-access-key-id"],
        &[&k],
    ));

    // Google.
    let k = cat(&["AI", "za", &rnd(25, 35, URLSAFE)]);
    rows.push(hit(
        "google api key in url",
        format!("https://maps.googleapis.com/maps/api/js?key={k}&callback=x"),
        &["google-api-key"],
        &[&k],
    ));
    let k = cat(&["ya", "29.", &rnd(26, 120, URLSAFE)]);
    rows.push(hit(
        "google oauth token",
        format!("access {k}"),
        &["google-oauth-token"],
        &[&k],
    ));

    // Stripe.
    let k = cat(&["sk", "_live_", &rnd(27, 24, ALNUM)]);
    rows.push(hit(
        "stripe live key quoted",
        format!("export STRIPE_KEY=\"{k}\""),
        &["stripe-secret-key"],
        &[&k],
    ));
    let k = cat(&["rk", "_test_", &rnd(28, 99, ALNUM)]);
    rows.push(hit(
        "stripe restricted key",
        k.clone(),
        &["stripe-secret-key"],
        &[&k],
    ));
    let k = cat(&["wh", "sec_", &rnd(29, 32, ALNUM)]);
    rows.push(hit(
        "stripe webhook secret",
        format!("signing: {k}"),
        &["stripe-webhook-secret"],
        &[&k],
    ));

    // Slack.
    let k = cat(&[
        "xo",
        "xb-",
        &rnd(30, 12, DIGITS),
        "-",
        &rnd(31, 13, DIGITS),
        "-",
        &rnd(32, 24, ALNUM),
    ]);
    rows.push(hit(
        "slack bot token",
        format!("SLACK_BOT_TOKEN={k}"),
        &["slack-token"],
        &[&k],
    ));
    let path = cat(&[
        "T",
        &rnd(33, 8, BASE32),
        "/B",
        &rnd(34, 8, BASE32),
        "/",
        &rnd(35, 24, ALNUM),
    ]);
    rows.push(hit(
        "slack webhook",
        format!("curl https://hooks.slack.com/services/{path} -d @msg.json"),
        &["slack-webhook"],
        &[&path],
    ));
    let k = cat(&[
        "xa",
        "pp-1-",
        &rnd(36, 11, BASE32),
        "-",
        &rnd(37, 13, DIGITS),
        "-",
        &rnd(38, 64, HEX),
    ]);
    rows.push(hit(
        "slack app token",
        format!("app: {k}"),
        &["slack-app-token"],
        &[&k],
    ));

    // Telegram.
    let k = cat(&[&rnd(39, 10, DIGITS), ":", "AA", &rnd(40, 33, URLSAFE)]);
    rows.push(hit(
        "telegram bot token",
        format!("BOT_TOKEN={k}"),
        &["telegram-bot-token"],
        &[&k],
    ));
    let k = cat(&["7", &rnd(41, 9, DIGITS), ":", "AA", &rnd(42, 33, URLSAFE)]);
    rows.push(hit(
        "telegram token in api url",
        format!("https://api.telegram.org/bot{k}/sendMessage?chat_id=1"),
        &["telegram-bot-token"],
        &[&k],
    ));

    // npm, Hugging Face.
    let k = cat(&["np", "m_", &rnd(43, 36, ALNUM)]);
    rows.push(hit(
        "npm token in npmrc",
        format!("//registry.npmjs.org/:_authToken={k}\n"),
        &["npm-token"],
        &[&k],
    ));
    let k = cat(&["h", "f_", &rnd(44, 34, ALNUM)]);
    rows.push(hit(
        "huggingface token",
        format!("HF_TOKEN={k}"),
        &["huggingface-token"],
        &[&k],
    ));

    // JWT.
    let k = cat(&[
        "ey",
        "J",
        &rnd(45, 30, URLSAFE),
        ".",
        "ey",
        "J",
        &rnd(46, 60, URLSAFE),
        ".",
        &rnd(47, 43, URLSAFE),
    ]);
    rows.push(hit(
        "jwt in cookie",
        format!("Cookie: session={k}; Path=/"),
        &["jwt"],
        &[&k],
    ));

    // Private keys.
    let (block, body) = pem("RSA ", 50, 12, "\n");
    rows.push(hit(
        "rsa private key block",
        format!("Ключ:\n{block}\nконец"),
        &["private-key"],
        &[&body],
    ));
    let (block, body) = pem("OPENSSH ", 60, 6, "\r\n");
    rows.push(hit(
        "openssh key with crlf",
        block,
        &["private-key"],
        &[&body],
    ));
    let (block, body) = pem("", 70, 8, "\\n");
    rows.push(hit(
        "private key escaped in json",
        format!("{{\"type\": \"service_account\", \"private_key\": \"{block}\\n\", \"client_email\": \"a@b.iam\"}}"),
        &["private-key"],
        &[&body],
    ));
    let (block, body) = pem("EC ", 80, 3, "\n");
    rows.push(hit(
        "ec key unterminated",
        block.replace("-----END EC PRIVATE KEY-----", ""),
        &["private-key"],
        &[&body],
    ));

    // Authorization headers.
    let k = rnd(90, 40, URLSAFE);
    rows.push(hit(
        "authorization bearer",
        format!("Authorization: Bearer {k}"),
        &["bearer-token"],
        &[&k],
    ));
    let k = rnd(91, 64, BASE64);
    rows.push(hit(
        "curl bearer header",
        format!("curl -H \"authorization: bearer {k}\" https://api.example.org/v1"),
        &["bearer-token"],
        &[&k],
    ));
    let k = rnd(92, 32, BASE64);
    rows.push(hit(
        "basic auth",
        format!("Authorization: Basic {k}=="),
        &["basic-auth"],
        &[&k],
    ));

    // Connection strings.
    rows.push(hit(
        "postgres url",
        "DATABASE_URL=postgres://user:pass@localhost:5432/app".to_owned(),
        &["url-password"],
        &[":pass@"],
    ));
    let pw = rnd(93, 14, ALNUM);
    rows.push(hit(
        "mysql url with random password",
        format!("mysql://root:{pw}@db:3306/shop"),
        &["url-password"],
        &[&pw],
    ));
    let pw = rnd(94, 12, ALNUM);
    rows.push(hit(
        "redis url with cyrillic",
        format!("Подключение: redis://default:{pw}@cache:6379 — готово"),
        &["url-password"],
        &[&pw],
    ));

    // Values after names.
    let pw = cat(&["Pa", "ss", "w0rd!", "2024", "xq"]);
    rows.push(hit(
        "password env",
        format!("PASSWORD={pw}"),
        &["generic-secret"],
        &[&pw],
    ));
    let k = rnd(95, 32, ALNUM);
    rows.push(hit(
        "api key in json",
        format!("{{\"api_key\": \"{k}\"}}"),
        &["generic-secret"],
        &[&k],
    ));
    let k = rnd(96, 40, URLSAFE);
    rows.push(hit(
        "client secret yaml",
        format!("  client_secret: {k}\n"),
        &["generic-secret"],
        &[&k],
    ));
    let pw = cat(&["hun", "ter2", "xyz9"]);
    rows.push(hit(
        "cyrillic password label",
        format!("Пароль: {pw}"),
        &["generic-secret"],
        &[&pw],
    ));
    let k = rnd(97, 30, ALNUM);
    rows.push(hit(
        "access token in query",
        format!("https://app.local/cb?access_token={k}&state=1"),
        &["generic-secret"],
        &[&k],
    ));
    let (a, b) = (rnd(98, 20, ALNUM), rnd(99, 20, ALNUM));
    rows.push(hit(
        "two secrets on one line",
        format!("TOKEN={a} DB_PASSWORD={b}"),
        &["generic-secret", "generic-secret"],
        &[&a, &b],
    ));
    let k = rnd(100, 24, ALNUM);
    rows.push(hit(
        "toml secret",
        format!("secret = '{k}'"),
        &["generic-secret"],
        &[&k],
    ));
    let k = rnd(101, 36, ALNUM);
    rows.push(hit(
        "api key arrow",
        format!("'apiKey' => '{k}',"),
        &["generic-secret"],
        &[&k],
    ));

    // Known values.
    let v = cat(&["my-", "vault-", &rnd(102, 10, ALNUM)]);
    let mut row = hit(
        "known value",
        format!("echo {v} > out"),
        &["known-secret"],
        &[&v],
    );
    row.known.push(v);
    rows.push(row);
    let v = cat(&["gh", "p_", &rnd(103, 36, ALNUM)]);
    let mut row = hit(
        "known value beats a rule",
        format!("x {v} y"),
        &["known-secret"],
        &[&v],
    );
    row.known.push(v);
    rows.push(row);
    let v = rnd(104, 8, DIGITS);
    let mut row = hit(
        "known value of digits",
        format!("pin {v}; again {v}"),
        &["known-secret", "known-secret"],
        &[&v],
    );
    row.known.push(v);
    rows.push(row);

    // Things that are not secrets.
    rows.push(clean(
        "commit hash",
        format!("commit {}\nAuthor: me", rnd(200, 40, HEX)),
    ));
    rows.push(clean(
        "short hash",
        format!("HEAD is now at {} fix: thing", rnd(201, 7, HEX)),
    ));
    rows.push(clean(
        "uuid",
        "session 550e8400-e29b-41d4-a716-446655440000 started".to_owned(),
    ));
    rows.push(clean(
        "base64 image",
        format!(
            "<img src=\"data:image/png;base64,{}==\">",
            rnd(202, 4000, BASE64)
        ),
    ));
    rows.push(clean(
        "windows path",
        r"C:\Users\alex\.ssh\id_ed25519 and C:\Projects\navak\target".to_owned(),
    ));
    rows.push(clean(
        "unix path",
        "/home/u/.config/gh/hosts.yml: permission denied".to_owned(),
    ));
    rows.push(clean(
        "docs example with dots",
        cat(&["Set OPENAI_API_KEY to s", "k-xxxx... from the dashboard"]),
    ));
    rows.push(clean(
        "docs example with x",
        cat(&["s", "k-", &"x".repeat(48)]),
    ));
    rows.push(clean(
        "github docs example",
        cat(&["gh", "p_", &"x".repeat(36)]),
    ));
    rows.push(clean(
        "aws docs example",
        cat(&["AK", "IAIOSFODNN7", "EXAMPLE"]),
    ));
    rows.push(clean(
        "env lookup",
        "api_key = os.environ[\"OPENAI_API_KEY\"]".to_owned(),
    ));
    rows.push(clean(
        "await call",
        "const token = await getToken();".to_owned(),
    ));
    rows.push(clean(
        "camel case field",
        "password: hashedPassword,".to_owned(),
    ));
    rows.push(clean(
        "settings path",
        "secret_key = settings.SECRET_KEY".to_owned(),
    ));
    rows.push(clean(
        "variable reference",
        "TOKEN=${GITHUB_TOKEN}".to_owned(),
    ));
    rows.push(clean(
        "number after token",
        "token_count = 12345678".to_owned(),
    ));
    rows.push(clean(
        "url without password",
        "postgres://localhost:5432/db and https://github.com/org/repo.git".to_owned(),
    ));
    rows.push(clean(
        "url password variable",
        "postgres://user:${DB_PASSWORD}@host/db".to_owned(),
    ));
    rows.push(clean(
        "bearer in prose",
        "Bearer token authentication is described below.".to_owned(),
    ));
    rows.push(clean(
        "public key",
        format!(
            "public_key = \"ssh-ed25519 {} me@host\"",
            rnd(203, 68, BASE64)
        ),
    ));
    rows.push(clean(
        "rust code",
        "fn key(&self) -> &str { &self.key }".to_owned(),
    ));
    rows.push(clean(
        "cargo lock checksum",
        format!("checksum = \"{}\"", rnd(204, 64, HEX)),
    ));
    rows.push(clean(
        "public key block",
        format!(
            "-----BEGIN PUBLIC KEY-----\n{}\n-----END PUBLIC KEY-----",
            rnd(205, 64, BASE64)
        ),
    ));
    rows.push(clean(
        "private key placeholder",
        "-----BEGIN RSA PRIVATE KEY-----\n...\n-----END RSA PRIVATE KEY-----".to_owned(),
    ));
    rows.push(clean(
        "russian prose",
        "Ключ API лежит в хранилище, токен в окне не показываем.".to_owned(),
    ));
    rows.push(clean(
        "ssh remote",
        "git@github.com:org/repo.git".to_owned(),
    ));
    rows.push(clean("masked password", "password=********".to_owned()));
    rows.push(clean(
        "sk inside a word",
        cat(&["task-", &rnd(206, 40, ALNUM)]),
    ));
    rows.push(clean("etag", format!("etag: \"{}\"", rnd(207, 32, HEX))));
    rows.push(clean(
        "npm command",
        "npm install --save-dev typescript".to_owned(),
    ));
    rows.push(clean(
        "time and date",
        "2026-12-05 12:34:56 build 1.2.3".to_owned(),
    ));
    rows.push(clean("short yaml value", "key: value".to_owned()));
    rows.push(clean(
        "basic in prose",
        "Basic authentication is used for the registry.".to_owned(),
    ));
    rows.push(clean(
        "docker digest",
        format!("sha256:{}", rnd(208, 64, HEX)),
    ));
    rows.push(clean("slack placeholder", cat(&["xo", "xb-your-token"])));
    rows.push(clean(
        "ruby symbol",
        "config.secret_key_base = Rails.application.credentials.secret_key_base".to_owned(),
    ));
    rows.push(clean(
        "password file path",
        "password_file = /etc/app/db_password.txt".to_owned(),
    ));
    let mut row = clean("short known value ignored", "abc abc".to_owned());
    row.known.push("abc".to_owned());
    rows.push(row);

    rows
}

#[test]
fn table_has_enough_rows() {
    let n = rows().len();
    println!("{n} rows");
    assert!(n >= 60, "{n} rows");
}

#[test]
fn every_row_masks_what_it_should_and_nothing_else() {
    let plain = redactor();
    let mut failures = Vec::new();
    for row in rows() {
        let known: Vec<&str> = row.known.iter().map(String::as_str).collect();
        let with_known;
        let r = if known.is_empty() {
            &plain
        } else {
            with_known = redactor_with(&known);
            &with_known
        };
        let out = r.redact(&row.text);
        let ids: Vec<&str> = out.spans.iter().map(|s| &*s.rule).collect();
        if ids != row.ids {
            let shown: Vec<String> = out
                .spans
                .iter()
                .map(|s| format!("{}={:?}", s.rule, &row.text[s.range.clone()]))
                .collect();
            failures.push(format!(
                "{}: expected {:?}, got {:?}",
                row.name, row.ids, shown
            ));
            continue;
        }
        if row.ids.is_empty() && out.text != row.text {
            failures.push(format!("{}: text changed", row.name));
        }
        for secret in &row.secrets {
            if out.text.contains(secret.as_str()) {
                failures.push(format!("{}: secret left in output", row.name));
            }
        }
        for span in &out.spans {
            let label = format!("‹secret: {}›", span.rule);
            if !out.text.contains(&label) {
                failures.push(format!("{}: no label {label}", row.name));
            }
        }
    }
    assert!(
        failures.is_empty(),
        "{} failures:\n{}",
        failures.len(),
        failures.join("\n")
    );
}
