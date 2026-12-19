// The Firefox host currently transports protective Stop. It never attaches to a tab.
const hostName = "dev.navak.browser";
const retryAlarm = "navak-firefox-reconnect";
let port = null;
let link = "offline";
let stopped = false;

const loaded = browser.storage.local.get("stopped").then(
  (saved) => { stopped ||= saved.stopped !== undefined && saved.stopped !== false; },
  () => { stopped = true; },
);

function indicator() {
  const message = stopped ? "stopped" : link === "ready" ? "stop" : link;
  return Promise.allSettled([
    browser.action.setTitle({ title: browser.i18n.getMessage(message) }),
    browser.action.setBadgeText({ text: stopped ? "■" : link === "offline" ? "!" : "" }),
    browser.action.setBadgeBackgroundColor({ color: stopped ? "#762b3c" : "#27466b" }),
    browser.action.setBadgeTextColor?.({ color: "#ffffff" }),
  ]);
}

function lost(connection) {
  if (connection !== port) return;
  port = null;
  link = "offline";
  return indicator();
}

function send(connection, message) {
  if (!connection || connection !== port) return false;
  try {
    connection.postMessage(message);
    return true;
  } catch {
    void lost(connection);
    return false;
  }
}

async function stop(connection, receipt) {
  stopped = true;
  if (receipt === undefined) {
    send(connection, { type: "stop", scope: "all", reason: "owner" });
  }
  const shown = indicator();
  await loaded;
  try {
    await browser.storage.local.set({ stopped: true });
  } catch {
    // The local latch remains set. A failed save cannot confirm the engine receipt.
    await shown;
    return;
  }
  if (receipt !== undefined) send(connection, { type: "stop_applied", receipt });
  await shown;
}

function receive(connection, message) {
  if (connection !== port || !message || typeof message !== "object") return;
  if (message.type === "status") {
    link = message.engine === "stop_only" ? "ready" : "offline";
    return indicator();
  }
  if (message.type === "protective_stop" && link === "ready" &&
      typeof message.receipt === "string" && message.receipt.length > 0 && message.receipt.length <= 128) {
    return stop(connection, message.receipt);
  }
}

async function connect() {
  await loaded;
  if (port) return;
  let connection;
  try {
    connection = browser.runtime.connectNative(hostName);
  } catch {
    link = "offline";
    return indicator();
  }
  port = connection;
  link = "pending";
  connection.onMessage.addListener((msg) => receive(connection, msg));
  connection.onDisconnect.addListener(() => lost(connection));
  send(connection, {
    type: "hello", proto: 1, ext_version: browser.runtime.getManifest().version,
    browser: "firefox", capabilities: ["protective_stop"], stopped,
  });
  return indicator();
}

browser.action.onClicked.addListener(() => stop(port));
browser.commands.onCommand.addListener((name) => {
  if (name === "stop-agent") return stop(port);
});
browser.alarms.onAlarm.addListener((alarm) => {
  if (alarm.name === retryAlarm) return connect();
});
browser.runtime.onStartup.addListener(connect);
browser.runtime.onInstalled.addListener(connect);
browser.alarms.create(retryAlarm, { periodInMinutes: 1 });
void connect();
