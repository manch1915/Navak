// Exercises the release states offline. Optionally pass a staged public latest.json.
import assert from 'node:assert/strict';
import { createHash } from 'node:crypto';
import { readFileSync } from 'node:fs';
import { configuredUrl, describeRelease, loadRelease, manifestLinks, releaseSummary, renderRelease } from '../src/components/release.mjs';
import { fetchPublishedManifest } from './published-manifest.mjs';

const read = (file) => readFileSync(new URL(file, import.meta.url), 'utf8');
const workspace = read('../../Cargo.toml').split('[workspace.package]')[1].split('\n[')[0];
const version = /^version\s*=\s*"([^"]+)"/m.exec(workspace)[1];
const body = Buffer.from('offline Velopack fixture');
const name = `Navak.Desktop-${version}-full.nupkg`;
const day = 86400000;
const utc = (time) => new Date(time).toISOString().replace(/\.\d{3}Z$/, 'Z');
const now = Date.now();
const manifest = {
  format: 1, version, channel: 'stable', pub_date: utc(now - day), expires: utc(now + day),
  package: { name, url: `https://releases.example.test/${name}`, size: body.length, sha256: createHash('sha256').update(body).digest('hex') },
};

let requests = 0;
const readManifest = async (url, options) => {
  requests++;
  assert.equal(url, '/repo/feed/latest.json');
  assert.equal(options.cache, 'no-store');
  return { ok: true, json: async () => manifest };
};
assert.equal(manifestLinks(undefined, '/repo/'), null);
assert.equal((await loadRelease(null, readManifest)).state, 'unpublished');
assert.equal(requests, 0);
for (const bad of ['javascript:alert(1)', 'data:text/html,x', 'file:///etc/passwd', 'http://bad.test/',
                    '//bad.test/feed', '/\\bad.test', 'https://user:pass@bad.test/', '../escape']) {
  assert.equal(configuredUrl(bad, '/repo/'), null, bad);
}
assert.equal(manifestLinks('feed/latest.json?download=1', '/repo/'), null);
assert.equal(configuredUrl('dir/..//bad.test', '/'), null);
const links = manifestLinks('feed/latest.json', '/repo');
assert.throws(() => describeRelease(manifest, Date.parse(manifest.expires)), /expired/);
for (const change of [
  { pub_date: utc(now - 2 * day), expires: utc(now - day) },
  { expires: utc(now - 3 * day) }, { expires: '2027-02-31T00:00:00Z' },
  { expires: null }, { pub_date: utc(now + 2 * day), expires: utc(now + 4 * day) },
  { channel: 'nightly' }, { version: '1.0.0-..' },
]) {
  assert.throws(() => describeRelease({ ...manifest, ...change }), undefined, JSON.stringify(change));
}
assert.deepEqual(links, { manifest: '/repo/feed/latest.json', signature: '/repo/feed/latest.json.minisig' });
assert.equal(configuredUrl('release-files/', '/repo'), '/repo/release-files/');
assert.equal(configuredUrl('https://releases.example.test/', '/repo'), 'https://releases.example.test/');
const { state, release } = await loadRelease(links.manifest, readManifest);
assert.equal(state, 'available');
assert.equal(requests, 1);
assert.equal(release.version, version);
assert.equal(release.name, name);
assert.equal(release.platform, 'Windows x64');
assert.equal(release.url, manifest.package.url);
assert.equal(release.sha256, manifest.package.sha256);
assert.equal(release.size, body.length);
const noSize = structuredClone(manifest);
delete noSize.package.size;
const noSizeRelease = describeRelease(noSize);
for (const [lang, unit] of [['en', 'MiB'], ['ru', 'МиБ']]) {
  assert.equal(releaseSummary(release, lang), `Navak ${version} · Windows x64 · ${body.length} ${lang === 'en' ? 'B' : 'Б'}`);
  assert.equal(releaseSummary({ ...release, size: 31457280 }, lang), `Navak ${version} · Windows x64 · 30 ${unit}`);
  assert.equal(releaseSummary(noSizeRelease, lang), `Navak ${version} · Windows x64`);
}
for (const url of ['javascript:alert(1)', 'data:text/plain,x', 'file:///file', '//bad.test/pkg',
                   'http://bad.test/pkg', 'https://bad.test/\u0000pkg']) {
  assert.throws(() => describeRelease({ ...manifest, package: { ...manifest.package, url } }));
}
for (const bad of [{ sha256: 'error' }, { name: '../file' }, { name: 'NUL.exe' }, { name: 'setup.' },
                   { name: 'update.PART' }, { size: -1 }, { size: 0 }, { size: '30 MB' }]) {
  assert.throws(() => describeRelease({ ...manifest, package: { ...manifest.package, ...bad } }));
}
for (const request of [
  async () => { throw new Error('offline'); },
  async () => ({ ok: false, status: 404 }),
  async () => ({ ok: true, json: async () => null }),
]) {
  assert.equal((await loadRelease(links.manifest, request)).state, 'unavailable');
}

// Exercise the same DOM updates as Download.astro without a browser or network.
const children = (nodes) => (selector) => nodes[selector];
const status = {}, anchor = {}, hash = {};
const file = { hidden: true, querySelector: children({ a: anchor, code: hash }) };
const box = {
  dataset: { releaseManifest: links.manifest, lang: 'ru', update: 'Скачать пакет обновления',
    failure: 'Данные выпуска недоступны.', expired: 'Срок действия манифеста выпуска истёк.' },
  querySelector: children({ '[role=status]': status, '[data-package]': file }),
};
await renderRelease(box, readManifest);
assert.equal(file.hidden, false);
assert.equal(status.textContent, releaseSummary(release, 'ru'));
assert.equal(anchor.href, manifest.package.url);
assert.equal(anchor.textContent, `Скачать пакет обновления · ${name}`);
assert.equal(hash.textContent, manifest.package.sha256);
await renderRelease(box, async () => ({ ok: true, json: async () => ({ ...manifest, expires: utc(now - 1000) }) }));
assert.equal(file.hidden, true);
assert.equal(status.textContent, box.dataset.expired);
await renderRelease(box, async () => ({ ok: false }));
assert.equal(file.hidden, true);
assert.equal(status.textContent, box.dataset.failure);

// Match what the published page can read, including redirects from a release CDN.
const pageOrigin = 'https://pages.example.test';
const feedUrl = 'https://feed.example.test/latest.json';
for (const [url, allowed, readable] of [
  [pageOrigin + '/feed/latest.json', null, true],
  [feedUrl, null, false],
  [feedUrl, 'https://another.example.test', false],
  [feedUrl, pageOrigin, true],
  [feedUrl, '*', true],
]) {
  const loaded = fetchPublishedManifest(url, pageOrigin, async (address, options) => {
    assert.equal(options.credentials, 'omit');
    assert.equal(options.cache, 'no-store');
    assert.equal(options.redirect, 'manual');
    assert.equal(options.headers.Origin, address.origin === pageOrigin ? undefined : pageOrigin);
    return new Response('manifest', { headers: allowed ? { 'Access-Control-Allow-Origin': allowed } : {} });
  });
  if (readable) assert.equal(await loaded, 'manifest');
  else await assert.rejects(loaded, /CORS/);
}
for (const [location, finalOrigin] of [['/new.json', pageOrigin], ['https://cdn.example.test/new.json', 'null']]) {
  const origins = [];
  const text = await fetchPublishedManifest(feedUrl, pageOrigin, async (url, { headers }) => {
    origins.push(headers.Origin);
    if (url.pathname === '/latest.json') {
      return new Response(null, { status: 302, headers: { Location: location, 'Access-Control-Allow-Origin': pageOrigin } });
    }
    return new Response('manifest', { headers: { 'Access-Control-Allow-Origin': finalOrigin } });
  });
  assert.equal(text, 'manifest');
  assert.deepEqual(origins, [pageOrigin, finalOrigin]);
}
let hops = 0;
await assert.rejects(fetchPublishedManifest(feedUrl, pageOrigin, async () => {
  hops++;
  return new Response(null, { status: 302, headers: { Location: '/unreadable' } });
}), /CORS/);
assert.equal(hops, 1);

// Resolve the actual links authored on the localized pages as a browser would.
for (const base of ['/', '/repo/']) {
  for (const lang of ['ru', 'en']) {
    const home = read(`../src/content/docs/${lang}/index.mdx`);
    const download = read(`../src/content/docs/${lang}/download.mdx`);
    const start = new URL(`${base}${lang}/`, 'https://site.example.test');
    const targets = [...home.matchAll(/^\s*link: (.+)$/gm)].map(([, href]) => new URL(href.trim(), start).pathname);
    assert.deepEqual(targets, [`${base}${lang}/download/`, `${base}${lang}/guide/`]);
    const guide = /\]\(([^)]+\/install\/)\)/.exec(download)[1];
    assert.equal(new URL(guide, new URL('download/', start)).pathname, `${base}${lang}/guide/install/`);
  }
}

if (process.argv[2]) {
  let value;
  if (process.argv[2] === '--published') {
    const links = manifestLinks(process.env.PUBLIC_LATEST_JSON_URL, process.env.SITE_BASE ?? '/');
    assert.ok(links, 'The published manifest URL is missing or invalid');
    const base = (process.env.SITE_BASE ?? '/').replace(/\/?$/, '/');
    for (const lang of ['en', 'ru']) {
      const page = read(`../dist/${lang}/download/index.html`).replaceAll('&amp;', '&');
      const boxTag = page.match(/<div\b[^>]*\bdata-release-manifest="[^"]*"[^>]*>/)?.[0];
      assert.ok(boxTag?.includes(`data-release-manifest="${links.manifest}"`), `${lang} download page uses another feed`);
      assert.ok(boxTag.includes(`data-lang="${lang}"`), `${lang} download page uses another language`);
      for (const href of Object.values(links)) {
        assert.ok(page.includes(`href="${href}"`), `${lang} download page is missing a verification link`);
      }
    }
    async function stagedFile(address) {
      const url = new URL(address, process.env.SITE_URL);
      assert.equal(url.protocol, 'https:');
      if (address.startsWith('/')) {
        assert.ok(url.pathname.startsWith(base));
        return read(`../dist/${url.pathname.slice(base.length)}`);
      }
      if (address === links.manifest) {
        return fetchPublishedManifest(url, new URL(process.env.SITE_URL).origin);
      }
      const response = await fetch(url, { credentials: 'omit', signal: AbortSignal.timeout(15000) });
      assert.ok(response.ok, `Release file returned HTTP ${response.status}`);
      return response.text();
    }
    value = JSON.parse(await stagedFile(links.manifest));
    // Catch missing sidecars and HTML error pages. Authenticity requires the trusted key and minisign.
    const signature = (await stagedFile(links.signature)).trim().split(/\r?\n/);
    assert.equal(signature.length, 4, 'Expected a detached minisign signature');
    assert.match(signature[0], /^untrusted comment: /);
    assert.equal(Buffer.from(signature[1], 'base64').length, 74);
    assert.match(signature[2], /^trusted comment: /);
    assert.equal(Buffer.from(signature[3], 'base64').length, 64);
  } else {
    value = JSON.parse(readFileSync(process.argv[2], 'utf8'));
  }
  const staged = describeRelease(value);
  assert.equal(staged.version, value.version);
  for (const lang of ['en', 'ru']) {
    box.dataset.lang = lang;
    await renderRelease(box, async () => ({ ok: true, json: async () => value }));
    assert.equal(file.hidden, false);
    assert.equal(status.textContent, releaseSummary(staged, lang));
    assert.equal(anchor.href, staged.url);
    assert.equal(hash.textContent, value.package.sha256);
  }
  console.log(releaseSummary(staged, 'en'), staged.name);
}
console.log('check-download: release states, expiry, metadata, HTTPS links and RU/EN navigation passed');
