// Checks site/connect.js in headless Chrome over the DevTools protocol. Node 22 or later,
// no packages. Chrome comes from $CHROME, PATH or the usual macOS location.
// Run: node tests/connect-page.mjs
import { spawn, spawnSync } from 'node:child_process';
import { once } from 'node:events';
import { mkdtempSync, readFileSync, rmSync } from 'node:fs';
import { createServer } from 'node:http';
import { tmpdir } from 'node:os';
import { extname, join } from 'node:path';
import { fileURLToPath } from 'node:url';
import assert from 'node:assert/strict';

const site = fileURLToPath(new URL('../site/', import.meta.url));
const types = { '.html': 'text/html', '.css': 'text/css', '.js': 'text/javascript', '.svg': 'image/svg+xml' };
const server = createServer((request, response) => {
  const path = new URL(request.url, 'http://x').pathname.replace(/\/$/, '/index.html');
  try {
    const body = readFileSync(join(site, path.replace(/\.\./g, '')));
    response.writeHead(200, { 'content-type': types[extname(path)] ?? 'application/octet-stream' });
    response.end(body);
  } catch {
    response.writeHead(404).end();
  }
});
await new Promise(resolve => server.listen(0, '127.0.0.1', resolve));
const origin = `http://127.0.0.1:${server.address().port}`;

const chrome = [process.env.CHROME, 'google-chrome', 'chromium', 'chromium-browser',
  '/Applications/Google Chrome.app/Contents/MacOS/Google Chrome']
  .find(name => name && !spawnSync(name, ['--version']).error);
assert.ok(chrome, 'Chrome not found; set CHROME');
const profile = mkdtempSync(join(tmpdir(), 'connect-page-'));
const browser = spawn(chrome, [
  '--headless=new', '--remote-debugging-port=0', `--user-data-dir=${profile}`,
  '--no-first-run', '--no-default-browser-check',
  // Stay on loopback: no background services, and every other host fails to resolve or connect.
  '--disable-background-networking', '--disable-component-update', '--disable-sync',
  '--disable-default-apps', '--disable-extensions', '--disable-domain-reliability',
  '--disable-client-side-phishing-detection', '--disable-breakpad', '--no-pings',
  '--host-resolver-rules=MAP * ~NOTFOUND, EXCLUDE 127.0.0.1', '--proxy-server=http://127.0.0.1:9',
  'about:blank',
], { stdio: ['ignore', 'ignore', 'pipe'] });

// Every way out (the end, a failure, a timeout, Ctrl-C, a cancelled CI job) comes through here.
// It stops Chrome, then the server, and removes the profile, within a few seconds.
let finished = false;
let stopping;
const sleep = ms => new Promise(resolve => setTimeout(resolve, ms));
function stop(code) {
  finished = true;
  stopping ??= (async () => {
    if (browser.exitCode === null && browser.signalCode === null) {
      const exited = once(browser, 'exit');
      browser.kill();
      const force = setTimeout(() => browser.kill('SIGKILL'), 3_000);
      await Promise.race([exited, sleep(6_000)]);
      clearTimeout(force);
    }
    server.closeAllConnections();
    server.close();
    rmSync(profile, { recursive: true, force: true, maxRetries: 5 });
  })();
  return code === undefined ? stopping : stopping.finally(() => process.exit(code));
}
process.once('SIGINT', () => stop(130));
process.once('SIGTERM', () => stop(143));
process.on('exit', () => browser.kill('SIGKILL'));
setTimeout(() => {
  console.log('not ok - timed out');
  stop(1);
}, 90_000).unref();

async function main() {
  const endpoint = await new Promise((resolve, reject) => {
    let text = '';
    browser.stderr.on('data', chunk => {
      text += chunk;
      const match = text.match(/DevTools listening on (ws:\/\/\S+)/);
      if (match) resolve(match[1]);
    });
    browser.on('exit', () => reject(new Error(`Chrome exited: ${text}`)));
  });

  const socket = new WebSocket(endpoint);
  await new Promise(resolve => socket.addEventListener('open', resolve, { once: true }));
  let next = 0;
  const pending = new Map();
  const waiting = [];
  socket.addEventListener('close', () => {
    if (finished) return;
    console.log('not ok - Chrome closed the DevTools connection');
    stop(1);
  });
  socket.addEventListener('message', ({ data }) => {
    const message = JSON.parse(data);
    if (message.id) {
      const { resolve, reject } = pending.get(message.id);
      pending.delete(message.id);
      message.error ? reject(new Error(message.error.message)) : resolve(message.result);
    } else {
      for (const wait of waiting.filter(w => w.method === message.method)) {
        waiting.splice(waiting.indexOf(wait), 1);
        wait.resolve(message.params);
      }
    }
  });
  const call = (method, params = {}, sessionId) => new Promise((resolve, reject) => {
    pending.set(++next, { resolve, reject });
    socket.send(JSON.stringify({ id: next, method, params, sessionId }));
  });
  const event = method => new Promise(resolve => waiting.push({ method, resolve }));

  const { targetId } = await call('Target.createTarget', { url: 'about:blank' });
  const { sessionId } = await call('Target.attachToTarget', { targetId, flatten: true });
  const page = (method, params) => call(method, params, sessionId);
  await page('Page.enable');
  await page('Emulation.setFocusEmulationEnabled', { enabled: true });
  async function run(expression) {
    const { result, exceptionDetails } = await page('Runtime.evaluate',
      { expression, awaitPromise: true, returnByValue: true });
    if (exceptionDetails) throw new Error(exceptionDetails.exception?.description ?? expression);
    return result.value;
  }
  let loads = 0;
  async function load(path) {
    const loaded = event('Page.loadEventFired');
    // A new query each time makes every load a new document, even with the same fragment.
    await page('Page.navigate', { url: `${origin}/?load=${++loads}${path}` });
    await loaded;
    await sleep(500); // Let Chrome finish the fragment navigation.
  }
  async function key(key, code = key, keyCode = 0) {
    for (const type of ['keyDown', 'keyUp']) {
      await page('Input.dispatchKeyEvent', { type, key, code, windowsVirtualKeyCode: keyCode });
    }
    await sleep(100);
  }
  const state = () => run(`({
    open: document.getElementById('connect-guide').open,
    focus: document.activeElement.id,
    selected: document.querySelector('#connect-guide [aria-selected=true]').id,
    hash: location.hash,
    history: history.length,
  })`);

  const failures = [];
  async function check(name, test) {
    try {
      await test();
      console.log(`ok - ${name}`);
    } catch (error) {
      failures.push(name);
      console.log(`not ok - ${name}\n  ${error.message.replaceAll('\n', '\n  ')}`);
    }
  }

  await check('a cold #connect link keeps focus on the selected tab', async () => {
    await load('#connect');
    assert.deepEqual((({ open, focus }) => ({ open, focus }))(await state()), { open: true, focus: 'chatgpt' });
    await key('ArrowRight', 'ArrowRight', 39);
    assert.equal((await state()).selected, 'claude');
  });

  await check('closing clears #connect, and following it again reopens the guide', async () => {
    await load('#connect');
    const before = (await state()).history;
    await key('Escape', 'Escape', 27);
    assert.deepEqual((({ open, hash, history }) => ({ open, hash, history }))(await state()),
      { open: false, hash: '', history: before });
    await run(`location.hash = 'connect'`);
    await sleep(200);
    assert.equal((await state()).open, true);
    await key('Escape', 'Escape', 27);
    assert.equal((await state()).hash, '');
  });

  await check('the button opens the guide without a history entry', async () => {
    await load('');
    const before = (await state()).history;
    await run(`document.getElementById('connect').click()`);
    assert.deepEqual((({ open, hash, history }) => ({ open, hash, history }))(await state()),
      { open: true, hash: '', history: before });
    await key('Escape', 'Escape', 27);
    assert.equal((await state()).focus, 'connect');
  });

  const label = 'a'.repeat(63);
  const addresses = {
    'hr.acme.com': 'https://hr.acme.com/mcp/employee',
    'https://HR.Acme.com:443/mcp/employee': 'https://hr.acme.com/mcp/employee',
    'hr.example.com': '',
    'https://x.example.org': '',
    'example.net': '',
    'vpn.corp': '',
    'nas.home': '',
    'mx.mail': '',
    'hr.corp.internal': '',
    'hr.home.arpa': '',
    'x.test': '',
    'localhost': '',
    '10.0.0.1': '',
    'http://hr.acme.com': '',
    'hr.acme.com:8443': '',
    [`${label}.${label}.${label}.${label}.com`]: '',
    [`${'a.'.repeat(130)}com`]: '',
    'hr.acme.xn--p1ai': 'https://hr.acme.xn--p1ai/mcp/employee',
    'hr.localdomain': '',
    'localhost.localdomain': '',
    'hr.intranet': '',
    'hr.private': '',
    'a.b': '',
    'foo.1a': '',
    'foo.a1': '',
    '//hr.acme.com': '',
    '///hr.acme.com': '',
    'https://hr.acme.com/?': '',
    'https://hr.acme.com/#': '',
  };
  await check('the address field builds a URL only for usable public hosts', async () => {
    await load('');
    await run(`document.getElementById('connect').click(); document.querySelector('#connect-guide .custom').click()`);
    for (const [input, url] of Object.entries(addresses)) {
      const shown = await run(`(() => {
        const field = document.getElementById('teamstead-host');
        field.value = ${JSON.stringify(input)};
        field.dispatchEvent(new Event('input'));
        const endpoint = document.querySelector('#connect-guide .endpoint');
        return [endpoint.hidden ? '' : endpoint.querySelector('code').textContent, field.getAttribute('aria-invalid')];
      })()`);
      assert.deepEqual(shown, [url, String(!url)], input);
    }
  });
  return failures.length;
}

let failed = 1;
try {
  failed = await main();
} catch (error) {
  console.log(`not ok - ${error.message}`);
} finally {
  await stop();
}
if (failed) console.log(`${failed} failed`);
process.exit(failed ? 1 : 0);
