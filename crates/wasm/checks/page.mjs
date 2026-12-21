// Serves example/ and drives one headless Chrome page or Firefox page for the browser checks.
import { spawn } from 'node:child_process';
import { createServer } from 'node:http';
import { mkdtemp, readFile, rm, writeFile } from 'node:fs/promises';
import { tmpdir } from 'node:os';
import { extname, join } from 'node:path';
import { fileURLToPath } from 'node:url';

const root = fileURLToPath(new URL('../example/', import.meta.url));
const types = { '.html': 'text/html', '.js': 'text/javascript', '.css': 'text/css', '.mjs': 'text/javascript', '.wasm': 'application/wasm' };
export const requested = [];
/** Paths that answer 404, to test failed downloads. */
export const blocked = new Set();
export const server = createServer(async (request, response) => {
  let { pathname } = new URL(request.url, 'http://localhost');
  requested.push(pathname);
  if (pathname === '/check/block') { blocked.clear(); for (const path of request.url.split('?')[1]?.split(',') ?? []) if (path) blocked.add(path); return response.writeHead(204).end(); }
  if (pathname === '/blank.html') return response.writeHead(200, { 'content-type': 'text/html' }).end('<!doctype html><title>check</title>');
  try {
    if (pathname.endsWith('/')) pathname += 'index.html';
    if (pathname.includes('..') || blocked.has(pathname)) throw new Error('path');
    const body = await readFile(join(root, pathname));
    response.writeHead(200, { 'content-type': types[extname(pathname)] ?? 'application/octet-stream' }).end(body);
  } catch { response.writeHead(404).end(); }
});
await new Promise(resolve => server.listen(0, '127.0.0.1', resolve));
export const origin = `http://127.0.0.1:${server.address().port}`;

export async function launch(flags) {
  const profile = await mkdtemp(join(tmpdir(), 'terminal-engine-webgpu-'));
  const browser = spawn(process.env.CHROMIUM || '/usr/bin/google-chrome-stable', ['--headless=new', '--no-first-run',
    `--user-data-dir=${profile}`, '--remote-debugging-port=0', '--window-size=1000,700', ...flags, 'about:blank'], { stdio: ['ignore', 'ignore', 'pipe'] });
  const endpoint = await new Promise((resolve, reject) => {
    let output = '';
    browser.stderr.on('data', data => { output += data; const match = output.match(/ws:\/\/\S+/); if (match) resolve(match[0]); });
    browser.once('exit', code => reject(new Error(`Chrome exited ${code}: ${output}`)));
  });
  const [page] = (await (await fetch(`http://${new URL(endpoint).host}/json`)).json()).filter(target => target.type === 'page');
  const socket = new WebSocket(page.webSocketDebuggerUrl);
  await new Promise(resolve => { socket.onopen = resolve; });
  const pending = new Map();
  const waiting = [];
  const errors = [];
  let next = 0;
  socket.onmessage = ({ data }) => {
    const message = JSON.parse(data);
    if (message.id) { pending.get(message.id)(message); pending.delete(message.id); return; }
    if (message.method === 'Runtime.exceptionThrown') errors.push(message.params.exceptionDetails.exception?.description);
    if (message.method === 'Runtime.consoleAPICalled' && message.params.type === 'error') errors.push(message.params.args.map(a => a.value ?? a.description).join(' '));
    if (message.method === 'Log.entryAdded' && message.params.entry.level === 'error' && /WebGPU|WGSL|GPU/.test(message.params.entry.text)) errors.push(message.params.entry.text);
    const index = waiting.findIndex(item => item.method === message.method);
    if (index >= 0) waiting.splice(index, 1)[0].resolve();
  };
  const send = (method, params = {}) => new Promise((resolve, reject) => {
    pending.set(++next, message => message.error ? reject(new Error(`${method}: ${message.error.message}`)) : resolve(message.result));
    socket.send(JSON.stringify({ id: next, method, params }));
  });
  for (const domain of ['Page', 'Runtime', 'Log']) await send(`${domain}.enable`);
  return {
    errors, send,
    async open(path) {
      const loaded = new Promise(resolve => waiting.push({ method: 'Page.loadEventFired', resolve }));
      await send('Page.navigate', { url: origin + path });
      await loaded;
    },
    async run(script, ...args) {
      const { result, exceptionDetails } = await send('Runtime.evaluate', { awaitPromise: true, returnByValue: true,
        expression: `(${script})(${args.map(value => JSON.stringify(value)).join(',')})` });
      if (exceptionDetails) throw new Error(exceptionDetails.exception?.description ?? exceptionDetails.text);
      return result.value;
    },
    async screenshot(name) {
      if (!process.env.BROWSER_EVIDENCE_DIR) return;
      const { data } = await send('Page.captureScreenshot', { format: 'png' });
      await writeFile(join(process.env.BROWSER_EVIDENCE_DIR, `${name}.png`), Buffer.from(data, 'base64'));
    },
    async close() {
      socket.close();
      const exited = new Promise(resolve => browser.once('exit', resolve));
      browser.kill();
      await exited;
      await rm(profile, { recursive: true, force: true, maxRetries: 5 });
    },
  };
}

/** Firefox speaks WebDriver BiDi. It supports `open` and `run` only. */
export async function launchFirefox() {
  const profile = await mkdtemp(join(tmpdir(), 'terminal-engine-firefox-'));
  await writeFile(join(profile, 'user.js'), 'user_pref("dom.webgpu.enabled", true);\nuser_pref("gfx.webgpu.ignore-blocklist", true);\n');
  const browser = spawn(process.env.FIREFOX || '/usr/bin/firefox', ['--headless', '--no-remote', '--profile', profile, '--remote-debugging-port=0'],
    { stdio: ['ignore', 'ignore', 'pipe'] });
  const endpoint = await new Promise((resolve, reject) => {
    let output = '';
    browser.stderr.on('data', data => { output += data; const match = output.match(/ws:\/\/\S+/); if (match) resolve(match[0]); });
    browser.once('exit', code => reject(new Error(`Firefox exited ${code}: ${output}`)));
  });
  const socket = new WebSocket(`${endpoint}/session`);
  await new Promise((resolve, reject) => { socket.onopen = resolve; socket.onerror = () => reject(new Error('Firefox refused the connection')); });
  const pending = new Map();
  let next = 0;
  socket.onmessage = ({ data }) => { const message = JSON.parse(data); pending.get(message.id)?.(message); pending.delete(message.id); };
  const send = (method, params = {}) => new Promise((resolve, reject) => {
    pending.set(++next, message => message.type === 'error' ? reject(new Error(`${method}: ${message.message}`)) : resolve(message.result));
    socket.send(JSON.stringify({ id: next, method, params }));
  });
  const { capabilities } = await send('session.new', { capabilities: {} });
  const { contexts: [{ context }] } = await send('browsingContext.getTree');
  return {
    version: capabilities.browserVersion,
    open: path => send('browsingContext.navigate', { context, url: origin + path, wait: 'complete' }),
    async run(script, ...args) {
      const answer = await send('script.evaluate', { target: { context }, awaitPromise: true,
        expression: `(async () => JSON.stringify(await (${script})(${args.map(value => JSON.stringify(value)).join(',')})))()` });
      if (answer.type === 'exception') throw new Error(answer.exceptionDetails.text);
      return answer.result.value === undefined ? undefined : JSON.parse(answer.result.value);
    },
    async close() {
      const exited = new Promise(resolve => browser.once('exit', resolve));
      socket.close();
      browser.kill();
      await exited;
      await rm(profile, { recursive: true, force: true, maxRetries: 5 });
    },
  };
}
