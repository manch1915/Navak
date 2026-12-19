import { ApiError, device, pushRequest, sameDevice } from './api.js';
import { h, icon, iconButton } from './dom.js';
import { t } from './i18n.js';

const supported = () => globalThis.isSecureContext && 'serviceWorker' in navigator &&
  'PushManager' in globalThis && 'Notification' in globalThis;
function ours(registration) {
  return registration?.scope === new URL('/', location.origin).href &&
    registration.active?.scriptURL === new URL('/sw.js', location.origin).href;
}

function readyWorker(signal) {
  return new Promise((resolve, reject) => {
    const stop = () => finish(reject, new ApiError('failed'));
    const timer = setTimeout(stop, 15000);
    function finish(done, value) {
      clearTimeout(timer);
      signal.removeEventListener('abort', stop);
      done(value);
    }
    signal.addEventListener('abort', stop, { once: true });
    if (signal.aborted) return stop();
    navigator.serviceWorker.ready.then(reg => finish(resolve, reg), stop);
  });
}
function publicBytes(encoded) {
  const text = atob(encoded.replace(/-/g, '+').replace(/_/g, '/'));
  return Uint8Array.from(text, c => c.charCodeAt(0));
}
function samePublic(actual, expected) {
  if (!actual) return false;
  const bytes = new Uint8Array(actual);
  return bytes.length === expected.length && bytes.every((byte, i) => byte === expected[i]);
}
function descriptor(subscription) {
  const { endpoint, keys } = subscription.toJSON();
  return { endpoint, keys: { p256dh: keys.p256dh, auth: keys.auth } };
}
async function fingerprint(subscription) {
  const { endpoint, keys } = descriptor(subscription);
  const bytes = new TextEncoder().encode([endpoint, keys.p256dh, keys.auth].join('\0'));
  const hash = new Uint8Array(await crypto.subtle.digest('SHA-256', bytes));
  return Array.from(hash, n => n.toString(16).padStart(2, '0')).join('');
}
function activeDevice(marker, signal) {
  signal?.throwIfAborted();
  const current = device.load();
  if ((marker || current) && !sameDevice(marker, current)) throw new ApiError('device_changed');
}

async function localSubscription() {
  const registration = await navigator.serviceWorker.getRegistration('/');
  return ours(registration) ? registration.pushManager.getSubscription() : null;
}

// Pairing can replace the device cookie. Capture only the current subscription, so a
// later completion can never unsubscribe a replacement created by another tab.
export function previousNotices() {
  return supported() ? localSubscription().catch(() => null) : Promise.resolve(null);
}

// Explicit logout also stops the browser subscription. Clearing a cookie alone leaves
// delivery through a service worker possible even while no Navak page is open.
export async function forgetNotices(marker, signal, subscription = previousNotices(), requireLocal = false) {
  if (!supported()) return;
  try {
    const sub = await subscription;
    activeDevice(marker, signal);
    if (sub && !await sub.unsubscribe() && requireLocal) throw new ApiError('failed');
  } catch (error) {
    activeDevice(marker, signal);
    // Logout also removes the authenticated server subscription. During pairing an
    // orphaned browser subscription may be the only way to stop the old delivery.
    if (requireLocal) throw error;
  }
}

export function createNotices(marker) {
  if (!supported() || !marker?.scopes?.includes('read')) return null;
  const controller = new AbortController();
  const signal = controller.signal;
  let enabled = false;
  let known = false;
  let toggling = false;
  let refreshing = false;
  let serverFingerprint = null;
  const notice = h('div', { class: 'err', role: 'status', hidden: true });
  const button = iconButton('bellOff', t('push.enable'), { class: 'iconbtn', disabled: true, onclick: toggle });
  function show(next, fingerprint = null) {
    enabled = next;
    known = true;
    serverFingerprint = fingerprint;
    const label = t(next ? 'push.disable' : 'push.enable');
    button.replaceChildren(icon(next ? 'bell' : 'bellOff'));
    button.setAttribute('aria-label', label);
    button.setAttribute('aria-pressed', String(next));
    button.title = label;
  }
  function failed(error) {
    if (signal.aborted) return;
    notice.textContent = t(error.code === 'permission' ? 'push.permission' : 'push.failed');
    notice.hidden = false;
  }
  async function toggle() {
    if (button.disabled || toggling || refreshing || signal.aborted) return;
    if (!known) { await refresh(); return; }
    toggling = true;
    let changed = false;
    button.setAttribute('aria-disabled', 'true');
    button.setAttribute('aria-busy', 'true');
    notice.hidden = true;
    try {
      if (enabled) {
        const expected = serverFingerprint;
        await pushRequest(marker, { op: 'remove', fingerprint: expected }, signal);
        show(false);
        const sub = await localSubscription();
        if (sub && await fingerprint(sub) === expected) {
          activeDevice(marker, signal);
          await sub.unsubscribe();
        }
      } else {
        // Ask directly from the click, before registration or any network request.
        const permission = await Notification.requestPermission();
        if (permission !== 'granted') throw new ApiError('permission');
        activeDevice(marker, signal);
        const existing = await navigator.serviceWorker.getRegistration('/');
        if (existing && !ours(existing)) throw new ApiError('failed');
        activeDevice(marker, signal);
        await navigator.serviceWorker.register('/sw.js', { scope: '/' });
        const reg = await readyWorker(signal);
        if (!ours(reg)) throw new ApiError('failed');
        const { key } = await pushRequest(marker, { op: 'key' }, signal);
        const publicKey = publicBytes(key);
        let sub = await reg.pushManager.getSubscription();
        activeDevice(marker, signal);
        if (sub && !samePublic(sub.options.applicationServerKey, publicKey)) {
          await sub.unsubscribe();
          sub = null;
        }
        activeDevice(marker, signal);
        sub ||= await reg.pushManager.subscribe({ userVisibleOnly: true, applicationServerKey: publicKey });
        const state = await pushRequest(marker, { op: 'subscribe', application_key: key, subscription: descriptor(sub) }, signal);
        if (!state.enabled) throw new ApiError('failed');
        show(true, state.fingerprint);
      }
    } catch (error) { changed = error.code === 'push_changed'; failed(error); }
    finally {
      toggling = false;
      button.setAttribute('aria-busy', 'false');
      button.setAttribute('aria-disabled', 'false');
      if (changed) await refresh();
    }
  }
  async function refresh() {
    if (signal.aborted || refreshing || toggling) return;
    refreshing = true;
    button.setAttribute('aria-disabled', 'true');
    button.setAttribute('aria-busy', 'true');
    try {
      const state = await pushRequest(marker, { op: 'status' }, signal);
      show(state.enabled, state.fingerprint);
      notice.hidden = true;
      if (state.enabled) {
        const sub = await localSubscription();
        const matches = sub && await fingerprint(sub) === state.fingerprint;
        activeDevice(marker, signal);
        if (!matches) {
          notice.textContent = t('push.previous');
          notice.hidden = false;
        }
      }
    } catch (error) {
      if (error.code === 'not_found' || error.code === 'forbidden') button.hidden = true;
      else if (!signal.aborted) failed(error);
    } finally {
      refreshing = false;
      if (!signal.aborted) {
        button.disabled = false;
        button.setAttribute('aria-disabled', 'false');
        button.setAttribute('aria-busy', 'false');
      }
    }
  }
  globalThis.addEventListener?.('focus', refresh, { signal });
  document.addEventListener?.('visibilitychange', () => { if (!document.hidden) refresh(); }, { signal });
  refresh();
  return { button, notice, close: () => controller.abort() };
}
