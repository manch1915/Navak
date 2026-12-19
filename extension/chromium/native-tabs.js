// Numeric tab IDs and engine-assigned group IDs are the only ownership data sent to the host.
import * as S from "./state.js";

function validId(value) {
  return typeof value === "string" && /^[a-f0-9]{8}-(?:[a-f0-9]{4}-){3}[a-f0-9]{12}$/.test(value);
}

function validTab(value) {
  return Number.isInteger(value) && value > 0 && value <= 0x7fffffff;
}

function hasFields(object, fields) {
  return object !== null && typeof object === "object" && !Array.isArray(object) &&
    Object.keys(object).length === fields.length && fields.every(field => Object.hasOwn(object, field));
}

function validAction(action) {
  switch (action?.kind) {
    case "open_blank":
      return hasFields(action, ["kind", "label"]) && typeof action.label === "string" &&
        /^[A-Za-z0-9_-]{1,36}$/.test(action.label);
    case "release_group":
      return hasFields(action, ["kind"]);
    case "release_tab":
      return hasFields(action, ["kind", "tab"]) && validTab(action.tab);
    default:
      return false;
  }
}

export function nativeTabs({ openTab, releaseGroup, releaseTab, post, permitted }) {
  let epoch = null;
  const replies = new Map();
  const pending = new Map();
  const openings = new Map();

  function groups() {
    const state = S.get();
    if (!state.nativeGroups || Array.isArray(state.nativeGroups) || typeof state.nativeGroups !== "object") {
      state.nativeGroups = {};
    }
    return state.nativeGroups;
  }

  function current(mark) {
    return mark !== null && epoch === mark && permitted();
  }

  function report(mark, event) {
    if (current(mark)) post({type:"native_tab_report", report:{grant:mark.grant, event}});
  }

  function owned(mark, group) {
    return current(mark) && validId(group) && groups()[group] === mark.grant;
  }

  function retire() {
    epoch = null;
    replies.clear();
    pending.clear();
    openings.clear();
    const cleanup = [];
    for (const [group, grant] of Object.entries(groups())) {
      delete groups()[group];
      if (validId(group) && validId(grant)) cleanup.push(releaseGroup(group, () => {}));
    }
    return Promise.allSettled(cleanup);
  }

  // The first open creates the Chrome group. Later opens must observe that group ID.
  async function inOpeningOrder(group, open) {
    const previous = openings.get(group) ?? Promise.resolve();
    const next = previous.then(open, open);
    openings.set(group, next);
    try {
      return await next;
    } finally {
      if (openings.get(group) === next) openings.delete(group);
    }
  }

  async function command(cmd) {
    const mark = epoch;
    if (!current(mark) || !hasFields(cmd, ["grant", "delivery", "group", "action"]) ||
        cmd.grant !== mark.grant || !validId(cmd.delivery) || !validId(cmd.group)) return;

    const {delivery, group, action} = cmd;
    if (!validAction(action)) {
      report(mark, {kind:"failed", delivery});
      return;
    }
    const signature = JSON.stringify([group, action.kind, action.tab ?? action.label ?? null]);
    const previous = replies.get(delivery);
    if (previous) {
      if (previous.signature === signature) report(mark, previous.event);
      return;
    }
    if (pending.has(delivery)) return;
    if (action.kind === "release_group") {
      // A release can overtake the browser's pending create/group callbacks.
      for (const [key, item] of pending) {
        if (item.group === group) pending.delete(key);
      }
    }
    if (pending.size >= 4) {
      report(mark, {kind:"failed", delivery});
      return;
    }
    const item = {group};
    pending.set(delivery, item);
    function check(tab) {
      if (!owned(mark, group) || pending.get(delivery) !== item ||
          (tab !== undefined && S.ownerOf(tab) !== group)) throw new Error("native tab ownership changed");
    }

    let event = {kind:"failed", delivery};
    try {
      switch (action.kind) {
        case "open_blank": {
          const tab = await inOpeningOrder(group, async () => {
            if (!current(mark) || pending.get(delivery) !== item) throw new Error("native opening retired");
            if (!owned(mark, group)) {
              if (Object.hasOwn(S.get().groups, group) || S.tabsOf(group).length || Object.keys(groups()).length >= 64) {
                throw new Error("native tab group is unavailable");
              }
              groups()[group] = mark.grant;
            }
            check();
            const {tab} = await openTab(group, {url:"about:blank", title:action.label}, check);
            check(tab);
            return tab;
          });
          if (validTab(tab)) event = {kind:"opened", delivery, tab};
          break;
        }
        case "release_group":
          if (owned(mark, group)) {
            delete groups()[group];
            await releaseGroup(group, () => {});
          }
          event = {kind:"applied", delivery};
          break;
        case "release_tab":
          check();
          await releaseTab(group, action.tab);
          event = {kind:"applied", delivery};
          break;
      }
    } catch {
      // Browser error messages can include private addresses and page titles.
    }
    if (pending.get(delivery) === item) pending.delete(delivery);
    if (current(mark)) {
      // The engine retains one command per port. Keep recent replies for late polls.
      if (replies.size >= 64) replies.delete(replies.keys().next().value);
      replies.set(delivery, {signature, event});
      report(mark, event);
    }
  }

  return {
    retire,
    command,
    pair(grant) {
      if (!validId(grant) || !permitted() || epoch?.grant === grant) return;
      void retire();
      epoch = {grant};
    },
    observe() {
      return current(epoch) ? epoch : null;
    },
    moved(mark, tab, former, next) {
      if (!validTab(tab) || !current(mark)) return;
      const from = owned(mark, former) ? former : null;
      const to = owned(mark, next) ? next : null;
      if (from !== to) report(mark, {kind:"moved", tab, from, to});
    },
    closed(mark, tab, former) {
      if (validTab(tab) && owned(mark, former)) report(mark, {kind:"closed", tab});
    },
  };
}
