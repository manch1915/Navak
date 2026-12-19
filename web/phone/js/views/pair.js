// Pairing: one-time code (from the QR link or typed), device name, then the check code that
// must match the Navak window on the computer.

import { h } from '../dom.js';
import { t } from '../i18n.js';
import { pair, device, isDemo } from '../api.js';
import { forgetNotices, previousNotices } from '../notices.js';

function guessName() {
  const ua = navigator.userAgent || '';
  const os = /iPhone/.test(ua) ? 'iPhone' : /iPad/.test(ua) ? 'iPad' : /Android/.test(ua) ? 'Android' : 'Phone';
  const browser = /CriOS|Chrome/.test(ua) ? 'Chrome' : /FxiOS|Firefox/.test(ua) ? 'Firefox' : /Safari/.test(ua) ? 'Safari' : 'Browser';
  return `${os}, ${browser}`;
}

/** `initialCode` comes from the `#c=` link fragment, already removed from the address bar. */
export function createPair({ initialCode, notice, onDone }) {
  let controller = null;
  const codeInput = h('input', {
    class: 'field', type: 'text', inputmode: 'text', autocomplete: 'off', autocapitalize: 'off',
    autocorrect: 'off', spellcheck: 'false', id: 'pair-code', required: !isDemo(),
  });
  const nameInput = h('input', { class: 'field', type: 'text', id: 'pair-name', autocomplete: 'off' });
  nameInput.value = guessName();
  codeInput.value = initialCode || '';
  const status = h('div', { class: 'err', role: 'alert', hidden: true, id: 'pair-error' });
  const el = h('div', { class: 'pair' });
  const submit = h('button', { class: 'btn primary', type: 'submit' });
  const stop = h('button', { class: 'btn', type: 'button', text: t('common.cancel'), onclick: cancel });
  const form = h('form', { onsubmit: event => { event.preventDefault(); start(); } },
    h('div', null, h('label', { for: 'pair-code', text: t('pair.code') }), codeInput),
    h('div', null, h('label', { for: 'pair-name', text: t('pair.name') }), nameInput),
    status, submit, stop);

  function showError(text) {
    status.hidden = !text;
    status.textContent = text || '';
    codeInput.removeAttribute('aria-invalid');
    codeInput.removeAttribute('aria-describedby');
  }

  function showForm() {
    setBusy(false);
    el.replaceChildren(
      h('h1', { text: t('pair.title') }),
      h('p', { text: t('pair.intro') }),
      ...(isDemo() ? [h('p', { text: t('pair.demo') })] : []), form);
  }

  function setBusy(busy) {
    form.setAttribute('aria-busy', String(busy));
    codeInput.readOnly = nameInput.readOnly = busy;
    submit.disabled = busy;
    submit.textContent = t(busy ? 'pair.connecting' : 'pair.go');
    stop.hidden = !busy;
  }

  function showWaiting(checkCode) {
    const heading = h('h1', { text: t('pair.waiting'), tabindex: '-1' });
    el.replaceChildren(heading,
      h('div', { class: 'check', role: 'status' }, checkCode),
      h('p', { text: t('pair.check') }),
      h('button', { class: 'btn', type: 'button', text: t('common.cancel'), onclick: cancel }));
    heading.focus();
  }

  function cancel() {
    if (controller) controller.abort();
    controller = null;
    showError('');
    showForm();
    codeInput.focus();
  }

  async function start() {
    const code = codeInput.value.trim();
    if (controller || (!code && !isDemo())) return;
    showError('');
    controller = new AbortController();
    const mine = controller;
    setBusy(true);
    try {
      const name = nameInput.value.trim() || guessName();
      const prior = isDemo() ? null : await previousNotices();
      if (controller !== mine || mine.signal.aborted) return;
      const result = await pair(code, name, check => {
        if (controller === mine && !mine.signal.aborted) showWaiting(check);
      }, mine.signal, (previous, stopped) => forgetNotices(previous, mine.signal, prior, !stopped));
      if (controller !== mine || mine.signal.aborted) return;
      if (!isDemo()) device.save({ ...result, name });
      codeInput.value = ''; // the one-time code is spent; do not keep it around
      onDone();
    } catch (error) {
      if (controller !== mine || mine.signal.aborted) return;
      controller = null;
      showForm();
      const known = { denied: 'pair.denied', expired: 'pair.expired', bad_code: 'pair.bad_code', rate_limited: 'pair.rate_limited' };
      showError(t(known[error.code] || 'pair.failed'));
      if (error.code === 'bad_code' || error.code === 'expired') {
        codeInput.setAttribute('aria-invalid', 'true');
        codeInput.setAttribute('aria-describedby', status.id);
      }
      codeInput.focus();
    }
  }

  showForm();
  if (notice) showError(notice);
  // A link from the QR code carries the code: go straight to waiting for the owner.
  if (initialCode) start();
  return { el, update() {}, destroy() { if (controller) controller.abort(); controller = null; } };
}
