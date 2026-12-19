// Usage on Windows: node scripts/compare-history-search.mjs <path-to-navak.exe> <path-to-rg.exe>
import assert from 'node:assert/strict';
import { execFileSync } from 'node:child_process';
import { createHash, randomUUID } from 'node:crypto';
import fs from 'node:fs';
import os from 'node:os';
import path from 'node:path';
import { setTimeout as delay } from 'node:timers/promises';

const [clientArg, rgArg] = process.argv.slice(2);
if (process.platform !== 'win32' || !clientArg || !rgArg) {
  throw new Error('Pass the Windows CLI and ripgrep executable paths, in that order.');
}
const client = fs.realpathSync(clientArg);
const rg = fs.realpathSync(rgArg);
const stem = path.basename(client, '.exe');
const engine = fs.realpathSync(path.join(path.dirname(client), stem + '-engine.exe'));
const prefix = stem.toUpperCase() + '_';
const runId = randomUUID();
const scratchParent = fs.realpathSync(os.tmpdir());
const scratch = fs.mkdtempSync(path.join(scratchParent, 'navak-search-'));
const sessions = path.join(scratch, 'sessions');
const empty = path.join(scratch, 'empty');
const config = path.join(scratch, 'config');
const profile = path.join(scratch, 'profile');
const missingAgent = path.join(scratch, 'unavailable-agent.exe');
const system = process.env.SystemRoot;
const env = {
  SystemRoot: system, WINDIR: system, SystemDrive: path.parse(system).root.slice(0, 2),
  COMSPEC: path.join(system, 'System32', 'cmd.exe'), PATH: path.join(system, 'System32'),
  TEMP: scratch, TMP: scratch, USERPROFILE: profile, HOME: profile,
  APPDATA: path.join(profile, 'Roaming'), LOCALAPPDATA: path.join(profile, 'Local'),
  CLAUDE_CONFIG_DIR: path.join(profile, 'claude'), CODEX_HOME: path.join(profile, 'codex'),
  [prefix + 'HOME']: scratch, [prefix + 'ENGINE']: engine, [prefix + 'CODEX']: missingAgent,
  [prefix + 'PIPE']: '\\\\.\\pipe\\navak-search-' + runId,
  [prefix + 'AUTOSTART_VALUE']: 'NavakSearch-' + runId,
  [prefix + 'SECRET_PREFIX']: 'NavakSearch/' + runId + '/',
  [prefix + 'TEST_OFFSCREEN']: '1',
};

const count = 32;
const rows = 64;
const term = 'orchardmarker';
const expected = [];
function makeFixture() {
  for (const dir of [sessions, empty, config, env.APPDATA, env.LOCALAPPDATA, env.CLAUDE_CONFIG_DIR, env.CODEX_HOME]) {
    fs.mkdirSync(dir, { recursive: true });
  }
  const filePath = value => JSON.stringify(value.replaceAll('\\', '/'));
  fs.writeFileSync(path.join(config, 'config.toml'), [
    'schema_version = 8',
    '[claude]', 'path = ' + filePath(missingAgent),
    '[history]', 'rescan_minutes = 0', 'projects_dir = ' + filePath(empty),
    '[tray]', 'enabled = false', '[notifications]', 'enabled = false',
    '[search]', 'enabled = true', 'start_delay_secs = 3600', 'rescan_minutes = 0',
    'codex_sessions_dir = ' + filePath(sessions),
  ].join('\n') + '\n');
  let bytes = 0;
  for (let n = 0; n < count; n++) {
    const id = '00000000-0000-4000-8000-' + String(n).padStart(12, '0');
    const records = [];
    let offset = 0;
    for (let row = 0; row < rows; row++) {
      const text = 'Review the padding in the settings dialog. '.repeat(12) + 'entry ' + row;
      const matched = row === 32 && n % 8 === 0;
      if (matched) expected.push(id + ':' + offset);
      const line = JSON.stringify({
        timestamp: '2026-01-01T00:00:00Z', type: 'response_item',
        payload: { type: 'message', role: 'user',
          content: [{ type: 'input_text', text: matched ? text + ' ' + term : text }] },
      });
      records.push(line);
      offset += Buffer.byteLength(line) + 1;
    }
    const contents = records.join('\n') + '\n';
    bytes += Buffer.byteLength(contents);
    fs.writeFileSync(path.join(sessions, 'rollout-2026-01-01-' + id + '.jsonl'), contents);
  }
  return bytes;
}

function fileBytes(dir) {
  let bytes = 0;
  for (const entry of fs.readdirSync(dir, { withFileTypes: true })) {
    const child = path.join(dir, entry.name);
    if (entry.isDirectory()) bytes += fileBytes(child);
    if (entry.isFile()) bytes += fs.statSync(child).size;
  }
  return bytes;
}

const run = (exe, args) => execFileSync(exe, args, {
  cwd: scratch, env, encoding: 'utf8', windowsHide: true, timeout: 30000, stdio: ['ignore', 'pipe', 'pipe'],
});
const nav = (...args) => run(client, ['--no-autostart', ...args]);
const round = ms => Number(ms.toFixed(2));
function measure(tool) {
  const start = performance.now();
  const output = tool === 'navak'
    ? nav('search', '--json', term)
    : run(rg, ['--no-config', '--json', '-F', '-w', term, sessions]);
  const ms = round(performance.now() - start);
  let ids;
  if (tool === 'navak') {
    const { total, hits } = JSON.parse(output);
    assert.equal(total, expected.length);
    ids = hits.map(hit => hit.agent_session_id + ':' + hit.position);
  } else {
    const records = output.trim().split(/\r?\n/).map(line => JSON.parse(line));
    ids = records.filter(record => record.type === 'match').map(record => {
      const id = path.basename(record.data.path.text, '.jsonl').slice(-36);
      return id + ':' + record.data.absolute_offset;
    });
  }
  assert.deepEqual(ids.sort(), expected);
  return ms;
}

let started = false;
try {
  const bytes = makeFixture();
  const paths = nav('paths').toLowerCase();
  assert(paths.includes(scratch.toLowerCase()), 'The CLI did not select the disposable profile');
  run(client, ['engine', 'start']);
  started = true;
  const start = performance.now();
  nav('search', '--json', term);
  while (true) {
    const status = JSON.parse(nav('search', '--status', '--json'));
    if (status.error) throw new Error(status.error);
    if (!status.indexing && status.files === count && status.documents === count * rows) break;
    if (performance.now() - start > 120000) throw new Error('Index did not finish in 120 seconds');
    await delay(250);
  }
  const readyMs = round(performance.now() - start);
  const indexBytes = fileBytes(path.join(scratch, 'data', 'index'));
  const samples = { navak: [], ripgrep: [] };
  for (const tool of ['navak', 'ripgrep']) measure(tool);
  for (let i = 0; i < 12; i++) {
    for (const tool of i % 2 ? ['ripgrep', 'navak'] : ['navak', 'ripgrep']) {
      samples[tool].push(measure(tool));
    }
  }
  const medians = {};
  for (const [tool, values] of Object.entries(samples)) {
    const sorted = values.toSorted((a, b) => a - b);
    medians[tool] = round((sorted[5] + sorted[6]) / 2);
  }
  const sha = exe => createHash('sha256').update(fs.readFileSync(exe)).digest('hex');
  console.log(JSON.stringify({
    client: nav('--version').trim(), ripgrep: run(rg, ['--version']).split(/\r?\n/)[0],
    sha256: { client: sha(client), engine: sha(engine), ripgrep: sha(rg) }, node: process.version,
    windows: os.release(), arch: os.arch(), cpu: os.cpus()[0].model.trim(),
    files: count, messages: count * rows, bytes, matches: expected.length, indexBytes,
    indexReadyObservedMs: readyMs, medianMs: medians, samplesMs: samples,
  }, null, 2));
} finally {
  if (started) nav('engine', 'stop');
  if (path.dirname(scratch) === scratchParent && path.basename(scratch).startsWith('navak-search-')) {
    fs.rmSync(scratch, { recursive: true, force: true, maxRetries: 5, retryDelay: 250 });
  }
}
