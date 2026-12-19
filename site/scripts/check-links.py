"""Validate same-site links, fragments and assets in the generated Astro site."""

import os
from html.parser import HTMLParser
from pathlib import Path
from urllib.parse import unquote, urljoin, urlsplit


class Page(HTMLParser):
    def __init__(self, source):
        super().__init__()
        self.title = ""
        self.in_title = False
        self.links = []
        self.anchors = set()
        self.feed(source)
        self.close()

    def handle_starttag(self, tag, attrs):
        attrs = dict(attrs)
        if tag == "h1":
            self.in_title = True
        anchor = attrs.get("id") or (attrs.get("name") if tag == "a" else None)
        if anchor:
            self.anchors.add(anchor)
        if tag in ("a", "link") and attrs.get("href"):
            self.links.append(attrs["href"])
        if tag in ("img", "script", "source") and attrs.get("src"):
            self.links.append(attrs["src"])

    def handle_endtag(self, tag):
        if tag == "h1":
            self.in_title = False

    def handle_data(self, data):
        if self.in_title:
            self.title += data


def check_guide_titles(dist, pages, guide_root):
    problems = set()
    for locale, folder in (("ru", guide_root), ("en", guide_root / "en")):
        files = list(folder.glob("*.md"))
        names = {file.name for file in files}
        for required in {"README.md", "install.md"} - names:
            problems.add((f"{locale}/guide/", required, "missing guide source"))
        for file in files:
            slug = "" if file.name == "README.md" else file.stem
            target = dist / locale / "guide" / slug / "index.html"
            title = file.read_text(encoding="utf-8").splitlines()[0].removeprefix("# ")
            if target not in pages or pages[target].title != title:
                route = target.relative_to(dist).as_posix()
                problems.add((route, file.name, "guide title differs from its source language"))
    return problems


def check_site(dist, origin, base, guide_root=None):
    pages = {path: Page(path.read_text(encoding="utf-8")) for path in dist.rglob("*.html")}
    if dist / "index.html" not in pages:
        raise SystemExit("Build the site before checking its links.")
    problems = set()
    for path, page in pages.items():
        source = path.relative_to(dist).as_posix().removesuffix("index.html")
        for link in page.links:
            url = urlsplit(urljoin(origin + base + source, link))
            if url.scheme not in ("http", "https") or url.netloc != urlsplit(origin).netloc:
                continue
            resource = unquote(url.path)
            if not resource.startswith(base):
                problems.add((source, link, "outside deployment base"))
                continue
            target = (dist / resource[len(base):]).resolve()
            if target.is_dir():
                target = target / "index.html"
            if not target.is_relative_to(dist) or not target.is_file():
                problems.add((source, link, "missing file"))
            elif url.fragment and target in pages and unquote(url.fragment) not in pages[target].anchors:
                problems.add((source, link, "missing fragment"))
    link_errors = len(problems)
    if guide_root is not None:
        guide_errors = check_guide_titles(dist, pages, guide_root)
        problems.update(guide_errors)
        print(f"{len(guide_errors)} guide language errors")
    for source, link, reason in sorted(problems):
        print(f"{source or '/'} -> {link} ({reason})")
    print(f"{len(pages)} generated pages, {link_errors} broken internal links")
    return len(problems)


if __name__ == "__main__":
    dist = Path(__file__).resolve().parents[1] / "dist"
    origin = os.environ.get("SITE_URL", "https://example.invalid").rstrip("/")
    prefix = os.environ.get("SITE_BASE", "/").strip("/")
    guide_root = dist.parent.parent / "docs" / "user"
    base = f"/{prefix}/" if prefix else "/"
    raise SystemExit(bool(check_site(dist, origin, base, guide_root)))
