// Full permission review opened by the paired device's owner.
import { h } from '../dom.js';
import { t } from '../i18n.js';

export function permissionDialog(item, api, signal, close, submit, lostAccess) {
  const outgoing = item.kind === 'outbox';
  const action = t(outgoing ? 'out.approve' : 'req.allow_once');
  const title = h('h2', { id: 'permission-review-title', text: t(outgoing ? 'out.review' : 'req.review') });
  const identity = h('p', { id: 'permission-review-reference' },
    item.title ? [h('bdi', { text: item.title }), ' · '] : null,
    h('bdi', { dir: 'ltr', text: item.action.reference }));
  const tool = h('strong', { hidden: true });
  const input = h('pre', { class: 'review-input', hidden: true, tabindex: '0', dir: 'ltr',
    'aria-label': t(outgoing ? 'out.what' : 'req.arguments') });
  const status = h('p', { class: 'review-status', role: 'status', text: t('common.loading') });
  const cancel = h('button', { class: 'btn', type: 'button', autofocus: true, text: t('common.cancel'), onclick: close });
  const check = h('input', { type: 'checkbox', onchange: confirmRead });
  const checkRow = h('label', { class: 'review-check', hidden: true }, check, t(outgoing ? 'out.checked' : 'req.checked_arguments'));
  const allow = h('button', { class: 'btn primary', type: 'button', hidden: true,
    text: action, 'aria-label': action, onclick: () => {
      if (!active() || !finalTicket || waiting) return;
      waiting = true;
      submit(finalTicket);
    } });
  const dialog = h('dialog', { class: 'pending-confirm permission-review',
    'aria-labelledby': title.id, 'aria-describedby': identity.id, oncancel: event => {
      event.preventDefault();
      close();
    } }, title, identity, tool, input, status, checkRow, h('div', { class: 'actions' }, cancel, allow));
  let review;
  let finalTicket;
  let waiting = false;
  const active = () => !signal.aborted && dialog.isConnected && !document.hidden;

  function fail(error) {
    if (!active()) return;
    if (['device_changed', 'forbidden', 'unauthorized'].includes(error.code)) {
      close();
      lostAccess(error.code);
      return;
    }
    cancel.focus({ preventScroll: true });
    allow.hidden = checkRow.hidden = true;
    input.hidden = tool.hidden = true;
    input.textContent = tool.textContent = '';
    status.classList.remove('sr-only');
    status.hidden = false;
    const localOnly = outgoing ? 'out.on_machine' : 'req.on_machine';
    status.textContent = t(({ pending_changed: 'pending.card_changed', rate_limited: 'pair.rate_limited',
      review_on_computer: localOnly, not_found: localOnly })[error.code] || 'pending.unconfirmed');
  }

  async function load() {
    try {
      const result = await api.review(item.action, signal);
      if (!active()) return;
      review = result;
      if (!outgoing && result.confirmation === 'once') {
        finalTicket = result.ticket;
      } else {
        checkRow.hidden = false;
        allow.disabled = true;
        allow.textContent = outgoing ? action : t('req.allow');
      }
      tool.textContent = outgoing ? [t('out.to'), result.recipient, t('out.revision'), result.revision].join(' ') : result.tool;
      input.textContent = outgoing ? result.body : result.input;
      input.hidden = tool.hidden = allow.hidden = false;
      status.textContent = '';
      status.hidden = true;
    } catch (error) { fail(error); }
  }

  async function confirmRead() {
    if (!active() || !review || (!outgoing && review.confirmation !== 'twice') || !check.checked || waiting || finalTicket) return;
    waiting = true;
    // The checkbox keeps its position. A repeated tap can never land on Allow.
    cancel.focus({ preventScroll: true });
    check.disabled = true;
    status.classList.add('sr-only');
    status.hidden = false;
    status.textContent = t('common.loading');
    try {
      const ticket = await api.confirm(review, signal);
      if (!active()) return;
      finalTicket = ticket;
      title.textContent = t(outgoing ? 'out.confirm_again' : 'req.once_question');
      status.textContent = title.textContent;
      allow.disabled = false;
      waiting = false;
    } catch (error) { fail(error); }
  }

  load();
  return dialog;
}
