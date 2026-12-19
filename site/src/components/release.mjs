// The packer targets win-x64. Format 1 of latest.json does not carry a platform field.
const platform = 'Windows x64';
const day = 86400000;

class ExpiredManifest extends Error {}

// The update client accepts whole UTC seconds and allows one day of clock skew at publication.
function utcTime(text) {
  if (typeof text !== 'string' || !/^\d{4}-\d\d-\d\dT\d\d:\d\d:\d\dZ$/.test(text)) return NaN;
  const time = Date.parse(text);
  return Number.isFinite(time) && new Date(time).toISOString() === text.replace('Z', '.000Z') ? time : NaN;
}

function validVersion(version) {
  if (typeof version !== 'string') return false;
  const match = /^(?:0|[1-9]\d*)\.(?:0|[1-9]\d*)\.(?:0|[1-9]\d*)(?:-([0-9A-Za-z-]+(?:\.[0-9A-Za-z-]+)*))?(?:\+[0-9A-Za-z-]+(?:\.[0-9A-Za-z-]+)*)?$/.exec(version);
  return match !== null && !match[1]?.split('.').some(id => /^0\d+$/.test(id));
}

function httpsUrl(value) {
  if (typeof value !== 'string' || !/^https:\/\//i.test(value) || /[\x00-\x20\x7f\s\\]/.test(value)) return null;
  try {
    const url = new URL(value);
    return url.protocol === 'https:' && !url.username && !url.password ? url.href : null;
  } catch {
    return null;
  }
}

// An explicit HTTPS address or a path relative to the deployment base.
export function configuredUrl(value, base = '/') {
  const text = value?.trim();
  if (!text) return null;
  if (/^[a-z][\w+.-]*:/i.test(text)) return httpsUrl(text);
  if (/^(?:\/\/|[?#])|[\s\\]/.test(text)) return null;
  const root = new URL(base.replace(/\/?$/, '/'), 'https://site.invalid/');
  const url = new URL(text, root);
  return url.origin === root.origin && url.pathname.startsWith(root.pathname) && !url.pathname.startsWith('//')
    ? url.pathname + url.search + url.hash : null;
}

// The updater requests the configured manifest and the same address plus ".minisig".
export function manifestLinks(value, base) {
  const manifest = configuredUrl(value, base);
  return manifest && !/[?#]/.test(manifest) ? { manifest, signature: manifest + '.minisig' } : null;
}

export function describeRelease(manifest, now = Date.now()) {
  const pkg = manifest?.package;
  const url = httpsUrl(pkg?.url);
  const published = utcTime(manifest?.pub_date);
  const expires = utcTime(manifest?.expires);
  if (manifest?.format !== 1 || manifest.channel !== 'stable' || !validVersion(manifest.version)
      || !Number.isFinite(published) || !Number.isFinite(expires) || expires <= published || published > now + day
      || !url || typeof pkg.name !== 'string' || !/^[A-Za-z0-9_-][A-Za-z0-9._-]{0,99}$/.test(pkg.name)
      || /\.$|\.part$|^(?:con|prn|aux|nul|com\d|lpt\d)(?:\.|$)/i.test(pkg.name)
      || pkg.name.includes('..') || typeof pkg.sha256 !== 'string' || !/^[0-9a-f]{64}$/.test(pkg.sha256)
      || (pkg.size != null && (!Number.isSafeInteger(pkg.size) || pkg.size <= 0))) {
    throw new Error('Invalid release metadata');
  }
  if (now >= expires) throw new ExpiredManifest('Release manifest expired');
  return { version: manifest.version, platform, name: pkg.name, url, size: pkg.size ?? null, sha256: pkg.sha256 };
}

export async function loadRelease(manifest, request = fetch) {
  if (!manifest) return { state: 'unpublished' };
  try {
    const response = await request(manifest, { credentials: 'omit', cache: 'no-store', signal: AbortSignal.timeout(15000) });
    if (!response.ok) throw new Error('Manifest unavailable');
    return { state: 'available', release: describeRelease(await response.json()) };
  } catch (error) {
    return { state: error instanceof ExpiredManifest ? 'expired' : 'unavailable' };
  }
}

export function releaseSummary(release, lang) {
  const fields = [`Navak ${release.version}`, release.platform];
  if (release.size !== null) {
    const bytes = release.size < 1048576;
    const size = new Intl.NumberFormat(lang, { maximumFractionDigits: 1 }).format(bytes ? release.size : release.size / 1048576);
    const unit = bytes ? (lang === 'ru' ? 'Б' : 'B') : (lang === 'ru' ? 'МиБ' : 'MiB');
    fields.push(`${size} ${unit}`);
  }
  return fields.join(' · ');
}

export async function renderRelease(box, request = fetch) {
  const { releaseManifest, lang, failure, expired, loading, update, download } = box.dataset;
  const status = box.querySelector('[role=status]');
  const file = box.querySelector('[data-package]');
  status.textContent = loading;
  file.hidden = true;
  const result = await loadRelease(releaseManifest, request);
  if (result.state !== 'available') {
    status.textContent = result.state === 'expired' ? expired : failure;
    return;
  }
  const { release } = result;
  status.textContent = releaseSummary(release, lang);
  const anchor = file.querySelector('a');
  anchor.href = release.url;
  const label = release.name.toLowerCase().endsWith('.nupkg') ? update : download;
  anchor.textContent = `${label} · ${release.name}`;
  file.querySelector('code').textContent = release.sha256;
  file.hidden = false;
}
