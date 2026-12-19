// Approval cards: a permission request of an agent, and an action waiting in the outbox.
// The phone only ever offers "allow once" and "deny" (and send / do not send for the outbox).
// "Always allow", rules and mode changes do not exist here; the engine refuses them for a remote
// device as well.

import { h, clip } from '../dom.js';
import { t, errorText } from '../i18n.js';

// Per-card UI state survives re-renders: which step of a double confirmation the card is at,
// whether a call is in flight, the last error.
const ui = new Map();
function stateOf(key) {
  let s = ui.get(key);
  if (!s) {
    s = { stage: 0, busy: false, error: '' };
    ui.set(key, s);
  }
  return s;
}

// Tools that run a command line. The engine can say it outright with `double_confirm`; without
// that field the page treats these names as commands needing a second press.
const SHELL_TOOLS = new Set(['bash', 'powershell', 'shell', 'sh', 'cmd', 'run_command', 'exec_command', 'local_shell']);

function inputText(request) {
  const input = request.input;
  if (input === null || input === undefined) return '';
  if (typeof input === 'string') return input;
  if (typeof input.command === 'string') return input.command;
  if (Array.isArray(input.command)) return input.command.map(String).join(' ');
  try {
    return JSON.stringify(input, null, 2);
  } catch {
    return '';
  }
}

function sessionLine(store, sessionId, onOpen) {
  const session = store.sessions.get(sessionId);
  if (!session || !onOpen) return null;
  return h('div', { class: 'meta' }, t('req.session'), ': ',
    h('button', { class: 'link', type: 'button', onclick: () => onOpen(sessionId) }, session.title));
}

export function requestCard(store, request, { onOpen } = {}) {
  const key = `r:${request.id}`;
  const s = stateOf(key);
  const permission = request.kind === 'permission';
  const allowed = Array.isArray(request.allowed_decisions) ? request.allowed_decisions : [];
  const canAllow = permission && allowed.includes('allow_once');
  const canDeny = permission && allowed.includes('deny');
  const shell = SHELL_TOOLS.has(String(request.tool_name || '').toLowerCase());
  const double = request.double_confirm === true || (request.double_confirm === undefined && shell);
  const text = inputText(request);

  const run = async (decision) => {
    s.busy = true;
    s.error = '';
    store.changed();
    try {
      await store.answerRequest(request, decision);
      ui.delete(key);
    } catch (error) {
      s.busy = false;
      s.stage = 0;
      s.error = t('req.failed', { reason: errorText(error) });
      store.changed();
    }
  };
  const onAllow = () => {
    if (double && s.stage === 0) {
      s.stage = 1;
      store.changed();
    } else run('allow_once');
  };

  const title = request.display_name || request.tool_name || '';
  const card = h('section', { class: 'card', 'aria-label': t('req.question') },
    h('p', { class: 'q' }, permission ? t('req.question') : t('req.question_other')),
    h('div', { class: 'meta' }, t('req.tool'), ': ', title),
    sessionLine(store, request.session_id, onOpen),
    request.description ? h('div', { class: 'note' }, request.description) : null,
    text ? h('pre', { class: s.stage === 1 ? 'full' : '' }, s.stage === 1 ? text : clip(text, 1500)) : null,
    !text && request.input_bytes > 0 ? h('div', { class: 'note' }, t('req.truncated')) : null,
    request.blocked_path ? [h('div', { class: 'label' }, t('req.path')), h('pre', null, request.blocked_path)] : null,
    request.decision_reason ? [h('div', { class: 'label' }, t('req.reason')), h('div', { class: 'note' }, request.decision_reason)] : null,
    s.stage === 1 ? h('div', { class: 'note' }, t('req.confirm_note')) : null,
    canAllow || canDeny
      ? h('div', { class: 'actions' },
        canDeny
          ? h('button', { class: 'btn', type: 'button', disabled: s.busy, onclick: () => run('deny') }, t('req.deny'))
          : null,
        canAllow
          ? h('button', { class: 'btn primary', type: 'button', disabled: s.busy, onclick: onAllow },
            s.stage === 1 ? t('req.confirm_again') : t('req.allow_once'))
          : null)
      : h('div', { class: 'note' }, t('req.on_machine')),
    s.error ? h('div', { class: 'err', role: 'alert' }, s.error) : null);
  return card;
}

export function outboxCard(store, entry, { onOpen } = {}) {
  const key = `o:${entry.id}:${entry.revision}`;
  const s = stateOf(key);
  const klass = t(`out.class.${entry.class}`);
  const kindLabel = klass.startsWith('out.class.') ? entry.class : klass;

  const run = async (decision) => {
    s.busy = true;
    s.error = '';
    store.changed();
    try {
      await store.decideOutbox(entry, decision);
      ui.delete(key);
    } catch (error) {
      s.busy = false;
      s.stage = 0;
      s.error = t('req.failed', { reason: errorText(error) });
      store.changed();
    }
  };
  const onApprove = () => {
    // Anything that leaves the machine always takes two presses, with the full text on screen.
    if (s.stage === 0) {
      s.stage = 1;
      store.changed();
    } else run('approve');
  };

  return h('section', { class: 'card', 'aria-label': t('out.title') },
    h('p', { class: 'q' }, t('out.title')),
    h('div', { class: 'meta' }, kindLabel),
    sessionLine(store, entry.session_id, onOpen),
    h('div', { class: 'label' }, t('out.to')),
    h('pre', null, entry.recipient || ''),
    entry.mcp ? h('div', { class: 'note' }, t('out.mcp', { server: entry.mcp.server, tool: entry.mcp.tool })) : null,
    h('div', { class: 'label' }, t('out.what')),
    h('pre', { class: s.stage === 1 ? 'full' : '' }, s.stage === 1 ? entry.text : clip(entry.text, 1500)),
    entry.translation ? [h('div', { class: 'label' }, t('out.translation')), h('pre', null, clip(entry.translation, 1500))] : null,
    entry.edited ? h('div', { class: 'note' }, t('out.edited')) : null,
    s.stage === 1 ? h('div', { class: 'note' }, t('out.confirm_note')) : null,
    h('div', { class: 'actions' },
      h('button', { class: 'btn', type: 'button', disabled: s.busy, onclick: () => run('reject') }, t('out.reject')),
      h('button', { class: 'btn primary', type: 'button', disabled: s.busy, onclick: onApprove },
        s.stage === 1 ? t('out.confirm_again') : t('out.approve'))),
    s.error ? h('div', { class: 'err', role: 'alert' }, s.error) : null);
}

/** Card for a pending item of either kind. */
export function pendingCard(store, card, options) {
  return card.type === 'request' ? requestCard(store, card.item, options) : outboxCard(store, card.item, options);
}
