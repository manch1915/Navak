// Transcript pages expose role and text only. A bounded series of reads also works
// when a reply changes no public list row, or when identical messages repeat.
const REPLY_GAPS = [3000, 6000, 10000, 15000, 20000, 25000, 30000];

export function followReply(page, publish, accessError) {
  let active = null;
  let nextReadAt = 0;
  function stop() {
    if (!active) return;
    const run = active;
    active = null;
    clearTimeout(run.timer);
    clearTimeout(run.deadline);
    run.request?.abort();
    document.removeEventListener('visibilitychange', visibility);
  }
  function visibility() {
    if (document.hidden) stop();
  }
  function schedule(run, wait) {
    clearTimeout(run.timer);
    run.timer = setTimeout(() => read(run), Math.max(wait, nextReadAt - Date.now()));
  }
  async function read(run) {
    if (run !== active) return;
    if (document.hidden) { stop(); return; }
    if (!page.request) {
      const before = page.items;
      const request = new AbortController();
      run.request = request;
      nextReadAt = Date.now() + 3000;
      const timeout = setTimeout(() => request.abort(), 10000);
      try {
        const latest = await page.read(null, request.signal);
        if (!request.signal.aborted && !document.hidden && !page.request && before === page.items) publish(latest);
      } catch (error) {
        if (!request.signal.aborted && ['unauthorized', 'forbidden', 'device_changed', 'not_found', 'chat_unsupported'].includes(error.code)) {
          stop();
          accessError(error.code);
        } else if (!request.signal.aborted && error.code === 'rate_limited') stop();
      } finally {
        clearTimeout(timeout);
        run.request = null;
      }
    }
    if (run !== active) return;
    if (run.step < REPLY_GAPS.length) schedule(run, REPLY_GAPS[run.step++]);
    else stop();
  }
  return {
    start() {
      if (document.hidden) return;
      if (!active) {
        active = { timer: null, deadline: null, request: null, step: 0 };
        document.addEventListener('visibilitychange', visibility);
      }
      active.step = 0;
      clearTimeout(active.deadline);
      active.deadline = setTimeout(stop, 120000);
      if (!active.request) schedule(active, 0);
    },
    stop,
  };
}

/** Preserve an older page only when the two snapshots have an unambiguous overlap. */
export function transcriptTail(previous, latest, complete = false) {
  if (!previous.length) return latest;
  const same = (a, b) => a.role === b.role && a.text === b.text;
  if (complete && previous.length <= latest.length && previous.every((item, i) => same(item, latest[i]))) {
    return latest.slice(previous.length);
  }
  let overlap = 0;
  for (let n = 1; n <= Math.min(previous.length, latest.length); n++) {
    if (!latest.slice(0, n).every((item, i) => same(item, previous[previous.length - n + i]))) continue;
    if (overlap) return null;
    overlap = n;
  }
  return overlap ? latest.slice(overlap) : null;
}

// Watch just the visible list. A page read always carries the revision it actually saw.
export function followList(page, watch, canReplace, pending, update) {
  let request = null;
  let timer = null;
  let dirty = null;
  let retryAt = 0;
  let raced = false;
  let stopped = false;
  let missing = false;
  const available = () => !stopped && !document.hidden && navigator.onLine !== false;
  function pause() {
    clearTimeout(timer);
    timer = null;
    request?.abort();
  }
  function sync() {
    if (!available()) { pause(); return; }
    if (dirty && dirty !== page.cursor) { dirty = null; raced = false; pending(false); }
    if (missing || !page.cursor || page.request || page.error || request || timer !== null) return;
    if (dirty && (!canReplace() || page.paged)) return;
    timer = setTimeout(run, Math.max(0, retryAt - Date.now()));
  }
  async function run() {
    timer = null;
    if (!available() || page.request || page.error || !page.cursor) return;
    const cursor = page.cursor;
    if (dirty === cursor) {
      if (canReplace() && !page.paged) {
        retryAt = Date.now() + 5000;
        const outcome = await page.load(update, false, () => available() && canReplace() && !page.paged);
        if (outcome === 'list_changed') {
          // Retry one contested snapshot. After a second conflict wait for the
          // subscription to confirm the displayed page still needs a refresh.
          retryAt = Date.now() + (raced ? 15000 : 1000);
          if (raced) dirty = null;
          raced = !raced;
        } else if (outcome === 'published' && dirty !== null) {
          dirty = null;
          raced = false;
          pending(false);
        }
        sync();
      }
      return;
    }
    const mine = new AbortController();
    request = mine;
    // Even a continuously changing list leaves room in the device's rate budget.
    retryAt = Date.now() + 5000;
    const timeout = setTimeout(() => mine.abort(), 15000);
    try {
      const changed = await watch(cursor, mine.signal);
      if (!mine.signal.aborted && available() && changed && cursor === page.cursor) {
        dirty = cursor;
        raced = false;
        pending(true);
        retryAt = Math.min(retryAt, Date.now() + 400);
      } else {
        retryAt = Math.max(retryAt, Date.now() + 500);
      }
    } catch (error) {
      if (!mine.signal.aborted) {
        if (['unauthorized', 'forbidden', 'device_changed'].includes(error.code)) {
          page.cancel();
          page.clear();
          page.onAccessError(error.code);
          if (!stopped) {
            page.error = error.code;
            update();
          }
        } else if (error.code === 'not_found' || error.code === 'failed') {
          missing = true;
        } else {
          retryAt = Date.now() + (error.code === 'rate_limited' ? 60000 : 15000);
        }
      }
    } finally {
      clearTimeout(timeout);
      request = null;
      sync();
    }
  }
  document.addEventListener('visibilitychange', sync);
  globalThis.addEventListener('online', sync);
  globalThis.addEventListener('offline', sync);
  return { sync, stop() {
    stopped = true;
    pause();
    document.removeEventListener('visibilitychange', sync);
    globalThis.removeEventListener('online', sync);
    globalThis.removeEventListener('offline', sync);
  } };
}
