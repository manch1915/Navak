use std::fs::OpenOptions;
use std::io::{self, BufRead as _, BufReader, Read as _, Write as _};
use std::net::TcpStream;

// The browser requests these images only when the CSS condition matches. The fixture
// needs neither script execution nor access to the page's DOM or browsing data.
const PAGE: &str = r#"<!doctype html><html><head><meta name="viewport" content="width=device-width,initial-scale=1">
<style>
* { box-sizing: border-box; } body { margin: 0; background: #f3f5f1; color: #182d2b; font: 18px "Segoe UI", sans-serif; }
main { margin: 0 auto; max-width: 700px; padding: 28px 24px; }
h1 { margin: 0 0 6px; font-size: clamp(28px, 6vw, 44px); line-height: 1.1; }
p { margin: 0 0 24px; color: #536965; } ul { list-style: none; margin: 0; padding: 0; }
li { display: flex; align-items: center; gap: 18px; border-top: 1px solid #bdcfc9; padding: 18px 0; }
time { color: #116358; font-variant-numeric: tabular-nums; } aside { min-height: 1px; }
@media (device-width: 375px) and (min-width: 375px) and (max-width: 375px) { main { background-image: url('/phone.svg'); } }
@media (device-width: 768px) and (min-width: 768px) and (max-width: 768px) { main { background-image: url('/tablet.svg'); } }
@media (any-pointer: coarse) { aside { background-image: url('/touch.svg'); } }
</style></head><body><main lang="ru"><h1>Расписание студии</h1><p>Понедельник, 14 декабря</p>
<ul><li><time>10:00</time>Обсуждение макетов</li><li><time>13:30</time>Работа над прототипом</li>
<li><time>16:00</time>Просмотр результатов</li></ul></main><aside></aside></body></html>"#;
const IMAGE: &str = r#"<svg xmlns="http://www.w3.org/2000/svg" width="1" height="1"></svg>"#;

pub(super) fn respond(stream: &mut TcpStream, log: &str) -> io::Result<()> {
    let mut lines = BufReader::new((&mut *stream).take(16 * 1024)).lines();
    let Some(request) = lines.next().transpose()? else {
        return Ok(());
    };
    let mut document = false;
    for line in lines {
        let line = line?;
        if line.is_empty() {
            break;
        }
        document |= line.eq_ignore_ascii_case("sec-fetch-dest: document");
    }
    let route = request
        .strip_prefix("GET ")
        .and_then(|line| line.split_once(' '))
        .map(|(path, _)| path);
    // A project may send visitors to an internal route. The reload button must
    // request that route directly. Readiness probes still get a normal root response.
    if document && route == Some("/") {
        writeln!(
            OpenOptions::new().create(true).append(true).open(log)?,
            "entry"
        )?;
        return stream.write_all(
            b"HTTP/1.1 302 Found\r\nLocation: /schedule?day=monday#sessions\r\nContent-Length: 0\r\nCache-Control: no-store\r\nConnection: close\r\n\r\n",
        );
    }
    let snapshot_fixture =
        std::env::var("SNAPSHOT_FIXTURE_TOKEN").as_deref() == Ok("fixture-known-snapshot-marker");
    if snapshot_fixture && route == Some("/snapshot-revision") {
        let status = if std::path::Path::new(log)
            .with_file_name("snapshot-change")
            .is_file()
        {
            "200 OK"
        } else {
            "204 No Content"
        };
        return write!(
            stream,
            "HTTP/1.1 {status}\r\nContent-Length: 0\r\nCache-Control: no-store\r\nConnection: close\r\n\r\n"
        );
    }
    let fixture_page;
    let page = if snapshot_fixture {
        fixture_page = PAGE.replace(
            "</main>",
            r#"<button>Fixture accessibility control</button>
<p>fixture-known-snapshot-marker</p><span hidden>fixture-hidden-snapshot-marker</span>
<input type=password value='fixture-form-snapshot-marker'>
<input value='fixture-input-snapshot-marker'><textarea>fixture-textarea-snapshot-marker</textarea>
<div contenteditable='true'>fixture-editable-snapshot-marker</div>
<script>
const timer = setInterval(async () => {
  if (!matchMedia('(device-width: 375px)').matches) return;
  try {
    const signal = await fetch('/snapshot-revision', {cache: 'no-store'});
    if (signal.status === 200) { clearInterval(timer); location.replace('/snapshot-next'); }
  } catch {}
}, 500);
</script></main>"#,
        );
        fixture_page.as_str()
    } else {
        PAGE
    };
    let (content_type, body, event) = match route {
        Some("/" | "/schedule?day=monday") => (
            "text/html; charset=utf-8",
            page,
            document.then_some("document"),
        ),
        Some("/details?day=monday") => (
            "text/html; charset=utf-8",
            "<!doctype html><title>Schedule details</title><h1>Monday</h1>",
            document.then_some("details"),
        ),
        Some("/snapshot-next") if snapshot_fixture => (
            "text/html; charset=utf-8",
            "<!doctype html><h1>Replacement fixture document</h1>",
            document.then_some("next-document"),
        ),
        Some("/unfinished") => (
            "text/html; charset=utf-8",
            "<!doctype html><title>Saved draft</title>",
            document.then_some("saved-draft"),
        ),
        Some("/phone.svg") => ("image/svg+xml", IMAGE, Some("phone")),
        Some("/tablet.svg") => ("image/svg+xml", IMAGE, Some("tablet")),
        Some("/touch.svg") => ("image/svg+xml", IMAGE, Some("touch")),
        _ => ("text/plain", "", None),
    };
    if let Some(event) = event {
        writeln!(
            OpenOptions::new().create(true).append(true).open(log)?,
            "{event}"
        )?;
    }
    write!(
        stream,
        "HTTP/1.1 200 OK\r\nContent-Type: {content_type}\r\nContent-Length: {}\r\nCache-Control: no-store\r\nConnection: close\r\n\r\n{body}",
        body.len()
    )
}
