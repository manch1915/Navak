// A fake engine inside the page, for looking at the screens without Navak running (?demo=1).
// DemoSocket speaks the same JSON frames as the real WebSocket, so api.js and everything above
// it run unchanged. The data is invented. `?demo=1&flaky=1` drops the link once after 15 s to
// show the reconnect bar.

const now = () => Date.now();
const MIN = 60000;

function makeState() {
  const t0 = now();
  const projects = [
    { id: 'p1', path: 'C:/work/storefront', name: 'storefront' },
    { id: 'p2', path: 'C:/work/api-gateway', name: 'api-gateway' },
    { id: 'p3', path: 'C:/work/notes', name: 'notes' },
  ];
  const sessions = [
    { id: 's1', agent: 'claude', project_id: 'p1', title: 'Fix the cart total rounding', state: 'active', created_at: t0 - 50 * MIN, last_activity_at: t0 - 1 * MIN, preview: 'Running the test suite for the cart module…' },
    { id: 's2', agent: 'claude', project_id: 'p2', title: 'Add rate limits to the public routes', state: 'idle', attention: { reason: 'permission', since: t0 - 4 * MIN }, created_at: t0 - 3 * 60 * MIN, last_activity_at: t0 - 4 * MIN, preview: 'I need to run the migration check before continuing.' },
    { id: 's3', agent: 'codex', project_id: 'p1', title: 'Reply to the supplier about the delivery date', state: 'idle', attention: { reason: 'permission', since: t0 - 9 * MIN }, created_at: t0 - 5 * 60 * MIN, last_activity_at: t0 - 9 * MIN, preview: 'Draft is ready in the outbox.' },
    { id: 's4', agent: 'claude', project_id: 'p3', title: 'Summarise the week into the notes', state: 'idle', attention: { reason: 'turn_finished', since: t0 - 40 * MIN }, created_at: t0 - 26 * 60 * MIN, last_activity_at: t0 - 40 * MIN, preview: 'Done. Eleven entries added under 2026-W49.' },
    { id: 's5', agent: 'claude', project_id: 'p2', title: 'Investigate the flaky websocket test', state: 'failed', attention: { reason: 'failed', since: t0 - 70 * MIN }, created_at: t0 - 30 * 60 * MIN, last_activity_at: t0 - 70 * MIN, preview: 'The process exited unexpectedly.' },
    { id: 's6', agent: 'claude', project_id: 'p3', title: 'Clean up old drafts', state: 'asleep', created_at: t0 - 6 * 24 * 60 * MIN, last_activity_at: t0 - 2 * 24 * 60 * MIN, preview: 'Removed 14 drafts older than a month.' },
  ];
  const requests = [
    {
      id: 'r1', session_id: 's2', kind: 'permission', tool_name: 'Bash', display_name: 'Run command',
      description: 'Check the pending migrations before the change',
      input: { command: 'cargo run -p gateway -- migrate --dry-run && git diff --stat origin/main...HEAD' },
      input_bytes: 98, suggestions: [], allowed_decisions: ['allow_once', 'allow_session', 'deny', 'cancel'],
      decision_reason: 'The command is not in the allowed list', opened_at: t0 - 4 * MIN,
    },
  ];
  const outbox = [
    {
      id: 'o1', session_id: 's3', class: 'message', recipient: 'supplier@example.com',
      text: 'Hello,\n\nCould you confirm the delivery date for order 4471? We need it before the 18th.\n\nThank you.',
      source: 'agent', translation: 'Здравствуйте,\n\nПодтвердите, пожалуйста, дату поставки по заказу 4471. Она нужна до 18-го.\n\nСпасибо.',
      idempotency_key: 'demo-1', state: 'pending', edited: false, revision: 1, created_at: t0 - 9 * MIN,
    },
  ];
  const feeds = {
    s1: [
      { at: t0 - 48 * MIN, event: { kind: 'user_message', id: 'u1', text: 'The cart total is off by one cent when a discount applies to three items. Find out why.' } },
      { at: t0 - 47 * MIN, event: { kind: 'assistant_message', id: 'a1', blocks: [
        { type: 'text', text: 'I will start with the discount code and the rounding in the totals module.' },
        { type: 'tool_use', id: 'tu1', name: 'Grep', input: { pattern: 'round', path: 'src/cart' } },
      ] } },
      { at: t0 - 46 * MIN, event: { kind: 'tool_result', tool_use_id: 'tu1', content: 'src/cart/totals.ts:41: Math.round(price * qty * rate)' } },
      { at: t0 - 44 * MIN, event: { kind: 'assistant_message', id: 'a2', blocks: [
        { type: 'text', text: 'Found it: each line is rounded separately, so three rounded lines can differ from the rounded sum. I will round once, on the total, and add a test for the three-item case.' },
        { type: 'tool_use', id: 'tu2', name: 'Edit', input: { file_path: 'src/cart/totals.ts' } },
        { type: 'tool_use', id: 'tu3', name: 'Bash', input: { command: 'npm test -- cart' } },
      ] } },
      { at: t0 - 30 * MIN, event: { kind: 'turn_completed', outcome: 'completed', duration_ms: 108000, result: null, id: 't1' } },
      { at: t0 - 2 * MIN, event: { kind: 'user_message', id: 'u2', text: 'Good. Now run the whole suite, not only the cart module.' } },
    ],
    s2: [
      { at: t0 - 20 * MIN, event: { kind: 'user_message', id: 'u1', text: 'Add rate limits to the public routes, 60 requests a minute per address.' } },
      { at: t0 - 5 * MIN, event: { kind: 'assistant_message', id: 'a1', blocks: [
        { type: 'text', text: 'The limiter is in place. Before I continue I need to check that no migration is pending.' },
        { type: 'tool_use', id: 'tu1', name: 'Bash', input: { command: 'cargo run -p gateway -- migrate --dry-run' } },
      ] } },
    ],
    s3: [
      { at: t0 - 12 * MIN, event: { kind: 'user_message', id: 'u1', text: 'Write to the supplier and ask for the delivery date of order 4471.' } },
      { at: t0 - 9 * MIN, event: { kind: 'assistant_message', id: 'a1', blocks: [{ type: 'text', text: 'The draft is in the outbox for your approval.' }] } },
    ],
    s4: [
      { at: t0 - 42 * MIN, event: { kind: 'assistant_message', id: 'a1', blocks: [{ type: 'text', text: 'Done. Eleven entries added under 2026-W49.' }] } },
      { at: t0 - 40 * MIN, event: { kind: 'turn_completed', outcome: 'completed', duration_ms: 64000, id: 't1' } },
    ],
    s5: [
      { at: t0 - 75 * MIN, event: { kind: 'user_message', id: 'u1', text: 'Investigate the flaky websocket test.' } },
      { at: t0 - 70 * MIN, event: { kind: 'turn_completed', outcome: 'failed', duration_ms: 210000, id: 't1' } },
    ],
    s6: [],
  };
  return { projects, sessions, requests, outbox, feeds, queues: {}, waiting: {}, nextQueueId: 1, revision: 10 };
}

/** Looks like a WebSocket to api.js. */
export class DemoSocket {
  constructor() {
    this.readyState = 0;
    this.onopen = null;
    this.onmessage = null;
    this.onclose = null;
    this.onerror = null;
    this.timers = new Set();
    this.subs = { all: false, sessions: new Set(), summaries: false };
    DemoSocket.shared ||= makeState();
    this.s = DemoSocket.shared;
    this.later(() => {
      this.readyState = 1;
      if (this.onopen) this.onopen({});
      if (!this.s.started) {
        // The one session that is "working" when the demo opens finishes its turn after a few seconds.
        this.s.started = true;
        this.stream(this.session('s1'), 'run the whole suite', 5000);
      }
      if (new URLSearchParams(location.search).get('flaky') && !DemoSocket.dropped) {
        DemoSocket.dropped = true;
        this.later(() => this.close(1006), 15000);
      }
    }, 200);
  }

  later(fn, ms) {
    const id = setTimeout(() => {
      this.timers.delete(id);
      fn();
    }, ms);
    this.timers.add(id);
  }

  close(code = 1000) {
    if (this.readyState === 3) return;
    this.readyState = 3;
    for (const id of this.timers) clearTimeout(id);
    this.timers.clear();
    if (this.onclose) this.onclose({ code });
  }

  send(text) {
    const message = JSON.parse(text);
    this.later(() => this.handle(message), 60);
  }

  out(obj) {
    if (this.readyState === 1 && this.onmessage) this.onmessage({ data: JSON.stringify(obj) });
  }

  event(name, data) {
    this.out({ event: name, data });
  }

  session(id) {
    return this.s.sessions.find((x) => x.id === id);
  }

  touch(session) {
    this.s.revision += 1;
    session.last_activity_at = now();
    this.event('summary.changed', { revision: this.s.revision, summary: { ...session } });
  }

  handle({ id, method, params = {} }) {
    const ok = (result) => this.out({ id, result: result ?? null });
    const fail = (code, message) => this.out({ id, error: { code, message } });
    const s = this.s;
    switch (method) {
      case 'hello': return ok({ protocol_version: { major: 1, minor: 33 }, engine_version: 'demo', pid: 0 });
      case 'engine.status': return ok({ version: 'demo' });
      case 'engine.subscribe': this.subs.all = true; return ok();
      case 'summaries.subscribe': this.subs.summaries = true; return ok();
      case 'events.subscribe': if (params.session_id) this.subs.sessions.add(params.session_id); return ok();
      case 'events.unsubscribe': this.subs.sessions.delete(params.session_id); return ok();
      case 'projects.list': return ok(s.projects);
      case 'sessions.summaries': return ok({ summaries: s.sessions.map((x) => ({ ...x })), total: s.sessions.length, revision: s.revision });
      case 'requests.list': return ok(s.requests.filter((r) => !params.session_id || r.session_id === params.session_id));
      case 'outbox.list': return ok({ entries: s.outbox.filter((e) => !params.state || e.state === params.state) });
      case 'sessions.mark_read': return ok();
      case 'queue.list': return ok(s.queues[params.id] || []);
      case 'sessions.transcript': {
        const items = s.feeds[params.id];
        if (!items) return fail('not_found', 'no such session');
        return ok({ items, live: { seq: 0 } });
      }
      case 'sessions.send': return this.send_message(params, ok, fail);
      case 'queue.cancel': {
        for (const list of Object.values(s.queues)) {
          const at = list.findIndex((q) => q.id === params.item_id);
          if (at >= 0) {
            const [item] = list.splice(at, 1);
            this.event('queue.changed', { session_id: item.session_id });
            return ok({ ...item, status: 'cancelled' });
          }
        }
        return fail('not_found', 'no such item');
      }
      case 'requests.answer': return this.answer(params, ok, fail);
      case 'outbox.decide': return this.decide(params, ok, fail);
      default: return fail('unknown_method', method);
    }
  }

  send_message(params, ok, fail) {
    const session = this.session(params.id);
    if (!session) return fail('not_found', 'no such session');
    const text = String(params.text || '');
    const busy = session.state === 'active' || session.state === 'waking';
    const steer = params.delivery === 'steer' || params.steer === true;
    const feed = this.s.feeds[session.id];
    const deliver = () => {
      const item = { at: now(), event: { kind: 'user_message', id: `u${feed.length + 1}`, text } };
      feed.push(item);
      this.event('session.event', { session_id: session.id, event: item.event, at: item.at });
      session.state = 'active';
      session.attention = undefined;
      this.touch(session);
      this.stream(session, text);
    };
    const queueItem = {
      id: this.s.nextQueueId++, session_id: session.id, position: 1, text,
      status: busy && !steer ? 'queued' : 'sending', created_at: now(), delivery: steer ? 'steer' : 'after_turn',
    };
    if (busy && !steer) {
      (this.s.queues[session.id] ||= []).push(queueItem);
      this.event('queue.changed', { session_id: session.id });
      // Delivered when the running turn ends (see stream()).
      (this.s.waiting[session.id] ||= []).push({ queueItem, deliver });
    } else {
      deliver();
    }
    return ok(queueItem);
  }

  stream(session, userText, delay = 400) {
    const reply = `Understood: "${userText.slice(0, 60)}". I am looking at it now, and I will report back as soon as the checks finish.`;
    const chunks = reply.match(/.{1,14}/g) || [reply];
    let step = 0;
    const tick = () => {
      if (this.readyState !== 1) return;
      if (step < chunks.length) {
        this.event('session.event', { session_id: session.id, event: { kind: 'text_delta', text: chunks[step] } });
        step += 1;
        this.later(tick, 120);
        return;
      }
      const feed = this.s.feeds[session.id];
      const message = { at: now(), event: { kind: 'assistant_message', id: `a${feed.length + 1}`, blocks: [{ type: 'text', text: reply }] } };
      feed.push(message);
      this.event('session.event', { session_id: session.id, event: message.event, at: message.at });
      const done = { at: now(), event: { kind: 'turn_completed', outcome: 'completed', duration_ms: 4000, id: `t${feed.length + 1}` } };
      feed.push(done);
      this.event('session.event', { session_id: session.id, event: done.event, at: done.at });
      session.state = 'idle';
      session.preview = reply.slice(0, 80);
      this.touch(session);
      const next = (this.s.waiting[session.id] || []).shift();
      if (next) {
        const list = this.s.queues[session.id] || [];
        const at = list.findIndex((q) => q.id === next.queueItem.id);
        if (at >= 0) list.splice(at, 1);
        this.event('queue.changed', { session_id: session.id });
        next.deliver();
      }
    };
    this.later(tick, delay);
  }

  answer(params, ok, fail) {
    const at = this.s.requests.findIndex((r) => r.id === params.request_id);
    if (at < 0) return fail('not_found', 'request is gone');
    if (params.decision !== 'allow_once' && params.decision !== 'deny') return fail('forbidden', 'decision not allowed for this device');
    const [request] = this.s.requests.splice(at, 1);
    const session = this.session(request.session_id);
    this.event('request.closed', { session_id: request.session_id, request_id: request.id, reason: 'answered' });
    session.attention = undefined;
    session.state = 'active';
    this.touch(session);
    this.later(() => {
      session.state = 'idle';
      session.preview = params.decision === 'deny' ? 'Understood, I will not run it.' : 'The dry run is clean: no pending migrations.';
      session.attention = { reason: 'turn_finished', since: now() };
      this.touch(session);
    }, 2500);
    return ok(null);
  }

  decide(params, ok, fail) {
    const entry = this.s.outbox.find((e) => e.id === params.id);
    if (!entry) return fail('not_found', 'entry is gone');
    if (entry.revision !== params.expected_revision) return fail('conflict', 'text changed');
    entry.state = params.decision === 'approve' ? 'sent' : 'rejected';
    this.event('outbox.changed', { entry: { ...entry } });
    const session = this.session(entry.session_id);
    if (session) {
      session.attention = undefined;
      this.touch(session);
    }
    return ok({ entry: { ...entry }, already_done: false });
  }
}

/** Fake pairing for the demo: shows a check code, "approves" after two seconds. */
export function demoPair(onCheck, signal) {
  return new Promise((resolve, reject) => {
    onCheck('47');
    const timer = setTimeout(() => resolve({ device_id: 'demo-device' }), 2000);
    if (signal) {
      signal.addEventListener('abort', () => {
        clearTimeout(timer);
        reject(Object.assign(new Error('aborted'), { code: 'aborted' }));
      }, { once: true });
    }
  });
}
