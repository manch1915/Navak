// A browser reads the manifest from the Pages origin. Node's fetch does not enforce CORS.
export async function fetchPublishedManifest(initialUrl, pageOrigin, request = fetch) {
  let url = new URL(initialUrl);
  let origin = pageOrigin;
  let crossOrigin = false;
  const signal = AbortSignal.timeout(15000);
  for (let redirects = 0; redirects <= 20; redirects++) {
    if (url.protocol !== 'https:' || url.username || url.password) {
      throw new Error('The manifest must use HTTPS without credentials');
    }
    crossOrigin ||= url.origin !== pageOrigin;
    const response = await request(url, {
      credentials: 'omit', cache: 'no-store', redirect: 'manual', signal,
      headers: crossOrigin ? { Origin: origin } : {},
    });
    try {
      if (crossOrigin) {
        const allowed = response.headers.get('access-control-allow-origin');
        if (allowed !== '*' && allowed !== origin) {
          throw new Error('The manifest does not allow the download page to read its response (CORS)');
        }
      }
      if (![301, 302, 303, 307, 308].includes(response.status)) {
        if (!response.ok) throw new Error(`Release manifest returned HTTP ${response.status}`);
        return await response.text();
      }
      const location = response.headers.get('location');
      if (!location) throw new Error('The manifest redirect has no destination');
      const next = new URL(location, url);
      // Leaving a foreign origin for a different origin makes the browser send
      // "null" as the origin on the remaining hops.
      if (url.origin !== pageOrigin && next.origin !== url.origin) origin = 'null';
      url = next;
    } finally {
      if (!response.bodyUsed) await response.body?.cancel();
    }
  }
  throw new Error('Too many release manifest redirects');
}
