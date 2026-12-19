"""Exercise the installed artifact library in headless Chromium with all networking offline."""
import argparse
import hashlib
import html
from pathlib import Path
import re
import tempfile

from playwright.sync_api import expect, sync_playwright


LIB = "https://navak-lib.invalid"
SOURCE = "flowchart LR\nA[Start] --> B[Finish]"
MARKDOWN = "<h1>Notes</h1><pre><code>&lt;script&gt;</code></pre>"
TYPES = {
    "/markdown.css": "text/css",
    "/mermaid.css": "text/css",
    "/mermaid-init.mjs": "text/javascript",
    "/mermaid.min.js": "text/javascript",
}


def fixture(kind, source):
    label = hashlib.sha256((kind + "\0" + source).encode()).hexdigest()[:32]
    hosts = f"https://{label}.navak-artifact.invalid {LIB}"
    policy = (
        f"default-src 'none'; script-src 'unsafe-inline' {hosts}; style-src 'unsafe-inline' {hosts}; "
        f"img-src data: blob: {hosts}; font-src data: {hosts}; media-src data: blob: {hosts}; "
        "connect-src 'none'; frame-src 'none'; child-src 'none'; worker-src 'none'; "
        "object-src 'none'; manifest-src 'none'; form-action 'none'; base-uri 'none'"
    )
    head = (
        '<!DOCTYPE html>\n<html><head><meta http-equiv="Content-Security-Policy" content="'
        + policy + '"><meta charset="utf-8"><meta name="referrer" content="no-referrer">'
        + f'<link rel="stylesheet" href="{LIB}/{kind}.css"></head>'
    )
    if kind == "markdown":
        return head + f'<body class="markdown-body">{source}</body></html>'
    return (head + f'<body><pre class="mermaid">{html.escape(source)}</pre>'
            + f'<script type="module" src="{LIB}/mermaid-init.mjs"></script></body></html>')


def verify(context, library, kind, document, check_labels):
    policy_match = re.search(r'<head><meta http-equiv="Content-Security-Policy" content="([^"]+)">', document)
    assert policy_match, "Missing renderer CSP at the start of head"
    policy = html.unescape(policy_match[1])
    origin = re.search(r"https://[a-f0-9]{32}\.navak-artifact\.invalid", policy)[0]
    url = origin + "/index.html"
    allowed = {"/markdown.css"} if kind == "markdown" else set(TYPES) - {"/markdown.css"}
    served = []
    unexpected = []
    errors = []

    def serve(route):
        request = route.request
        if request.method == "GET" and request.url == url and request.resource_type == "document":
            route.fulfill(body=document, content_type="text/html; charset=utf-8", headers={
                "Content-Security-Policy": policy + "; frame-ancestors 'none'",
                "Referrer-Policy": "no-referrer",
            })
            return
        path = request.url.removeprefix(LIB)
        resource_type = "stylesheet" if path.endswith(".css") else "script"
        if (request.method == "GET" and request.url.startswith(LIB + "/") and path in allowed
                and request.resource_type == resource_type and request.frame.url == url
                and request.headers.get("origin", origin) == origin):
            served.append(path)
            route.fulfill(body=(library / path[1:]).read_bytes(), headers={
                "Content-Type": TYPES[path] + "; charset=utf-8",
                "Access-Control-Allow-Origin": origin,
                "Vary": "Origin",
                "Cache-Control": "no-store",
                "X-Content-Type-Options": "nosniff",
            })
            return
        unexpected.append(request.url)
        route.abort()

    page = context.new_page()
    page.on("pageerror", lambda error: errors.append(str(error)))
    page.on("requestfailed", lambda request: errors.append(request.url + " " + str(request.failure)))
    page.route("**/*", serve)
    page.goto(url)
    if kind == "markdown":
        expect(page.locator("h1")).to_have_text("Notes")
        expect(page.locator("code")).to_have_text("<script>")
        assert page.locator("body").evaluate("el => getComputedStyle(el).maxWidth !== 'none'")
    else:
        svg = page.locator("pre.mermaid > svg")
        expect(svg).to_be_visible()
        width, height = svg.evaluate("el => [el.viewBox.baseVal.width, el.viewBox.baseVal.height]")
        assert width > 0 and height > 0
        if check_labels:
            expect(svg.locator("g.node")).to_have_count(2)
            expect(svg.locator(".flowchart-link")).to_have_count(1)
            for label in ("Start", "Finish"):
                expect(svg).to_contain_text(label)
        assert page.evaluate("mermaid.mermaidAPI.getSiteConfig().securityLevel") == "strict"
    assert set(served) == allowed, (served, allowed)
    assert not unexpected and not errors, (unexpected, errors)
    print(f"{kind}: {len(served)} local assets, 0 external requests"
          + (f", SVG viewBox {width:g} x {height:g}" if kind == "mermaid" else ""))
    page.close()


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("library", type=Path, help="installed artifact-lib")
    parser.add_argument("--mermaid-page", type=Path, help="also verify the index.html written by diagram_fixture")
    parser.add_argument("--browser", help="override Playwright's Chromium executable")
    args = parser.parse_args()
    with tempfile.TemporaryDirectory(prefix="navak-artifact-") as profile, sync_playwright() as playwright:
        with playwright.chromium.launch_persistent_context(
            profile, headless=True, executable_path=args.browser, offline=True,
            service_workers="block", args=["--disable-background-networking", "--host-resolver-rules=MAP * ~NOTFOUND"],
        ) as context:
            verify(context, args.library, "markdown", fixture("markdown", MARKDOWN), False)
            verify(context, args.library, "mermaid", fixture("mermaid", SOURCE), True)
            if args.mermaid_page:
                verify(context, args.library, "mermaid", args.mermaid_page.read_text(encoding="utf-8"), True)


if __name__ == "__main__":
    main()
