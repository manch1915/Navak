// Bridge protocol shared with navak-browser-host and the engine.
// The host test reads the two constants below, so keep their exact form.

export const PROTOCOL_VERSION = 1;
export const HOST_NAME = "dev.navak.browser";

// Ping often enough that the service worker never reaches its 30 s idle limit:
// since Chrome 114 messages on a long-lived port extend its life, an open port alone does not.
export const PING_INTERVAL_MS = 20_000;

// Reconnect alarm. 30 s is the shortest period Chrome 120+ allows.
export const RECONNECT_ALARM = "navak-reconnect";
export const RECONNECT_PERIOD_MIN = 0.5;

// Detach from a tab after this long without commands, so the debugging bar does not linger.
export const IDLE_DETACH_MS = 30_000;

// Errors the extension reports in `res` messages.
export const ERR = Object.freeze({
  stopped: "stopped_by_user",
  notOwner: "tab_not_owned",
  notAllowed: "method_not_allowed",
  badUrl: "url_not_allowed",
  badRequest: "bad_request",
  cdp: "cdp_error",
  unknown: "unknown_method",
});

export function hello(extVersion, browser, stopId) {
  return { type: "hello", proto: PROTOCOL_VERSION, ext_version: extVersion, browser, capabilities: [COMMAND_PARTS, COMMAND_DELIVERY, "owner_pair_v1", "native_tabs_v1", "owner_resume_v1"],
    stopped: stopId != null, stop_id: stopId };
}

export function ok(id, result) {
  return { type: "res", id, ok: true, result: result ?? {} };
}

export function fail(id, code, message) {
  return { type: "res", id, ok: false, error: { code, message: message ?? code } };
}

export function event(tab, kind, data) {
  return { type: "event", tab, kind, data: data ?? {} };
}

export function stop(reason) {
  return { type: "stop", scope: "all", reason };
}
export const COMMAND_PARTS = "cmd_parts_v1";
export const COMMAND_DELIVERY = "cmd_delivery_v1";
const PART_BYTES = 512 * 1024;
const MAX_COMMAND = 8 * 1024 * 1024;
const encoder = new TextEncoder();

function fitsFragmentHeader(id) {
  return (Number.isSafeInteger(id) && id >= 0) ||
    (typeof id === "string" && id.length > 0 && id.length <= 128 && encoder.encode(id).length <= 128);
}

// One ordered transfer per native port. Keep the high-water mark when Stop or
// engine reconnection drops a partial message so resume cannot replay it.
export class CommandParts {
  highest = 0;
  delivery = null;
  pending = null;
  timer = null;

  constructor(onIncomplete) {
    this.onIncomplete = onIncomplete;
  }

  beginDelivery({transfer, id, total}) {
    if (!Number.isInteger(transfer) || transfer <= this.highest || transfer > 0xffffffff ||
        typeof id !== "string" || !/^[A-Za-z0-9_-]{22}$/.test(id) ||
        !Number.isInteger(total) || total < 1 || total > MAX_COMMAND) return false;
    const interrupted = this.discard();
    if (interrupted !== undefined) this.onIncomplete?.(interrupted);
    this.highest = transfer;
    this.delivery = {transfer, id, total};
    this.startTimer(transfer, id);
    return true;
  }

  deliveryId(transfer) {
    return this.delivery?.transfer === transfer ? this.delivery?.id : undefined;
  }

  startTimer(transfer, id) {
    this.timer = setTimeout(() => {
      if (this.pending?.transfer !== transfer && this.delivery?.transfer !== transfer) return;
      this.discard();
      this.onIncomplete?.(id);
    }, 15_000);
  }

  // A retired transfer has already been interrupted, rejected, or delivered.
  // Late parts cannot affect the current transfer or produce another response.
  retired(transfer) {
    return Number.isInteger(transfer) && transfer > 0 &&
      transfer <= this.highest && transfer !== this.pending?.transfer && transfer !== this.delivery?.transfer;
  }

  discard(through = 0) {
    const id = this.delivery?.id ?? this.pending?.id;
    if (Number.isInteger(through) && through >= 0 && through <= 0xffffffff) {
      this.highest = Math.max(this.highest, through);
    }
    clearTimeout(this.timer);
    this.timer = null;
    this.pending = null;
    this.delivery = null;
    return id;
  }

  push(part, negotiated = false) {
    if (negotiated && this.deliveryId(part.transfer) === undefined) return null;
    try {
      return this.append(part, negotiated);
    } catch (error) {
      this.discard();
      throw error;
    }
  }

  append(part, negotiated) {
    const { transfer, id, index, total, data } = part;
    if (!Number.isInteger(transfer) || transfer < 1 || transfer > 0xffffffff) {
      throw new Error("invalid transfer number");
    }
    if (negotiated && (this.delivery.id !== id || this.delivery.total !== total)) {
      throw new Error("part does not match delivery metadata");
    }
    const first = negotiated ? !this.pending : transfer > this.highest;
    this.highest = Math.max(transfer, this.highest);
    if (!fitsFragmentHeader(id) || !Number.isInteger(total) || total <= (negotiated ? 0 : 1024 * 1024) || total > MAX_COMMAND ||
        !Number.isSafeInteger(index) || index < 0 || index >= Math.ceil(total / PART_BYTES)) {
      throw new Error("invalid fragment header");
    }
    const size = Math.min(PART_BYTES, total - index * PART_BYTES);
    if (typeof data !== "string" || data.length !== 4 * Math.ceil(size / 3)) {
      throw new Error("invalid fragment length");
    }
    if (first) {
      if (this.pending || index !== 0) throw new Error("unexpected start of transfer");
      this.pending = { transfer, id, total, next: 0, bytes: new Uint8Array(total) };
      if (!negotiated) this.startTimer(transfer, id);
    }
    const state = this.pending;
    if (!state || state.transfer !== transfer || state.id !== id || state.total !== total || state.next !== index) {
      throw new Error("out of order or replayed fragment");
    }
    const binary = atob(data);
    if (binary.length !== size || btoa(binary) !== data) throw new Error("invalid fragment encoding");
    const offset = index * PART_BYTES;
    for (let at = 0; at < size; at++) state.bytes[offset + at] = binary.charCodeAt(at);
    state.next++;
    if (offset + size < total) return null;
    this.discard();
    const cmd = JSON.parse(new TextDecoder("utf-8", { fatal: true }).decode(state.bytes));
    if (!cmd || cmd.type !== "cmd" || (!negotiated && cmd.id !== id) ||
        (negotiated && typeof cmd.id !== "string" && !(Number.isInteger(cmd.id) && cmd.id >= 0)) ||
        (negotiated && total > 1024 * 1024 && !fitsFragmentHeader(cmd.id)) ||
        typeof cmd.method !== "string" || !cmd.method ||
        typeof cmd.session !== "string" || !cmd.session) throw new Error("invalid reconstructed command");
    return cmd;
  }
}
