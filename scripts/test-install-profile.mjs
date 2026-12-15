// Compare synthetic profile data from the installed old and upgraded clients.
import assert from 'node:assert/strict';
import { spawn } from 'node:child_process';
import { once } from 'node:events';
import { mkdir, readFile } from 'node:fs/promises';
import { createServer } from 'node:net';
import { join } from 'node:path';
import { setTimeout as delay } from 'node:timers/promises';

const [mode, executable, profile, expectedVersion] = process.argv.slice(2);
assert(['seed', 'verify'].includes(mode) && expectedVersion, 'Usage: test-install-profile.mjs <seed|verify> <exe> <profile> <version>');
const nativeProfile = join(profile, 'native');
const webviewProfile = join(profile, 'webview');
const knownServers = join(nativeProfile, 'known_servers.txt');
const oldHost = 'old-install-fixture.invalid';
const newHost = 'new-install-fixture.invalid';
const oldFingerprint = 'a1:'.repeat(31) + 'a1';
const newFingerprint = 'b2:'.repeat(31) + 'b2';
const preferences = {
  'finchspeak.audioDevices': { input: 'Synthetic QA microphone', output: 'Synthetic QA speaker' },
  'finchspeak.voiceSettings': {
    settings: { input_gain: 1.25, vad_threshold_db: -45, push_to_talk: false, monitor: false, voice_enhancement: true },
    key: 'F8', muteKey: 'F9', deafenKey: 'F10',
  },
  'finchspeak.outbox': [{
    client_msg_id: '00000000-0000-4000-8000-000000000001', channel_id: '00000000-0000-4000-8000-000000000002',
    content: 'Synthetic queued message', attachments: [], timestamp: 1,
  }],
};

async function waitFor(description, check) {
  for (const end = Date.now() + 30_000; Date.now() < end;) {
    if (await check()) return;
    await delay(150);
  }
  throw new Error('Timed out waiting for ' + description);
}

await mkdir(nativeProfile, { recursive: true });
const listener = createServer().listen(0, '127.0.0.1');
await once(listener, 'listening');
const { port } = listener.address();
await new Promise((resolve, reject) => listener.close((error) => error ? reject(error) : resolve()));
const client = spawn(executable, {
  cwd: profile,
  env: {
    ...process.env,
    PATH: join(process.env.SystemRoot, 'System32'),
    FINCHSPEAK_PROFILE_DIR: nativeProfile,
    WEBVIEW2_USER_DATA_FOLDER: webviewProfile,
    WEBVIEW2_ADDITIONAL_BROWSER_ARGUMENTS: '--remote-debugging-address=127.0.0.1 --remote-debugging-port=' + port,
  },
  stdio: 'ignore',
  windowsHide: true,
});
let socket;
let requestId = 0;
const closed = once(client, 'close');
void closed.catch(() => {}); // Spawn failure is also checked below.
async function evaluate(fn, ...args) {
  const expression = '(' + fn.toString() + ')(...' + JSON.stringify(args) + ')';
  const id = ++requestId;
  const signal = AbortSignal.timeout(8_000);
  const response = new Promise((resolve, reject) => {
    signal.addEventListener('abort', () => reject(new Error('WebView evaluation timed out')), { once: true });
    socket.addEventListener('message', ({ data }) => {
      const reply = JSON.parse(data);
      if (reply.id === id) resolve(reply);
    }, { signal });
  });
  socket.send(JSON.stringify({ id, method: 'Runtime.evaluate', params: { expression, awaitPromise: true, returnByValue: true } }));
  const reply = await response;
  assert(!reply.error && !reply.result?.exceptionDetails, 'Installed client did not complete the profile check');
  return reply.result.result.value;
}

try {
  await once(client, 'spawn');
  let endpoint;
  await waitFor('installed WebView', async () => {
    assert.equal(client.exitCode, null, 'Installed client stopped during the profile check');
    let pages;
    try {
      pages = await (await fetch('http://127.0.0.1:' + port + '/json/list', { signal: AbortSignal.timeout(1_000) })).json();
    } catch {
      return false;
    }
    const candidate = pages.find((page) => page.type === 'page' && /^https?:\/\/tauri\.localhost\/(?:index\.html)?$/.test(page.url));
    if (!candidate) return false;
    endpoint = new URL(candidate.webSocketDebuggerUrl);
    assert.equal(endpoint.origin, 'ws://127.0.0.1:' + port, 'Unexpected WebView debugging endpoint');
    return true;
  });
  socket = new WebSocket(endpoint);
  await once(socket, 'open', { signal: AbortSignal.timeout(8_000) });
  await waitFor('client IPC', () => evaluate(() => typeof window.__TAURI_INTERNALS__?.invoke === 'function'));
  const invoke = (command, args) => evaluate((name, input) => window.__TAURI_INTERNALS__.invoke(name, input), command, args ?? {});
  assert.equal(await invoke('app_version'), expectedVersion, 'Incorrect installed client version');
  assert.equal(await invoke('get_current_user'), null, 'Expected a profile without a signed-in user');
  if (mode === 'seed') {
    await evaluate((fixtures) => {
      for (const [key, value] of Object.entries(fixtures)) localStorage.setItem(key, JSON.stringify(value));
    }, preferences);
    await invoke('trust_fingerprint', { hostname: oldHost, fingerprint: oldFingerprint });
    assert.equal((await readFile(knownServers, 'utf8')).trim(), oldHost + ' ' + oldFingerprint);
    // Allow Chromium to commit its buffered local storage before terminating the smoke-test client.
    await delay(6_000);
  } else {
    const saved = await evaluate((keys) => Object.fromEntries(keys.map((key) => [key, JSON.parse(localStorage.getItem(key))])), Object.keys(preferences));
    assert.deepEqual(saved, preferences, 'Device preferences, hotkeys or queued message data changed in the upgrade');
    await waitFor('voice preferences to apply', async () => (await invoke('get_voice_settings')).input_gain === 1.25);
    await invoke('trust_fingerprint', { hostname: newHost, fingerprint: newFingerprint });
    const fingerprints = (await readFile(knownServers, 'utf8')).trim().split(/\r?\n/);
    assert.deepEqual(fingerprints.sort(), [newHost + ' ' + newFingerprint, oldHost + ' ' + oldFingerprint]);
    console.log('PASS isolated trusted server, device preferences, hotkeys and legacy queue storage');
  }
} finally {
  socket?.close();
  if (client.exitCode === null && client.signalCode === null) client.kill();
  await closed;
}
