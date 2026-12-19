// node crates/wasm/checks/browser.mjs --host /path/to/terminal-engine-browser-host
// Requires agent-browser, Chromium, Firefox 150+, Python 3, and the built WASM package.
// Temporary data is removed on exit. BROWSER_EVIDENCE_DIR retains requested screenshots outside the repository.
import { spawn, execFile } from 'node:child_process';
import { promisify } from 'node:util';
import { mkdtemp, readFile, writeFile, rm } from 'node:fs/promises';
import { tmpdir } from 'node:os';
import { join, resolve } from 'node:path';
import { randomBytes } from 'node:crypto';
import { checkOffline } from './browser-offline.mjs';
import { checkInteractive } from './browser-interactive.mjs';

const exec = promisify(execFile);
const args = process.argv.slice(2);
if (args.length !== 2 || args[0] !== '--host') throw new Error('Usage: node crates/wasm/checks/browser.mjs --host /path/to/terminal-engine-browser-host');
const directory = await mkdtemp(join(tmpdir(), 'terminal-engine-browser-'));
const token = randomBytes(32).toString('hex');
const sessions = [];
let host;
const report = {};
async function resourceSample(daemonPid) {
  const { stdout } = await exec('ps', ['-eo', 'pid=,ppid=,rss='], { timeout: 3000 });
  const processes = stdout.trim().split('\n').map(line => line.trim().split(/\s+/).map(Number));
  const owned = new Set([daemonPid]);
  let changed;
  do {
    changed = false;
    for (const [pid, parent] of processes) {
      if (owned.has(parent) && !owned.has(pid)) { owned.add(pid); changed = true; }
    }
  } while (changed);
  return { browserTreeKiB: processes.reduce((sum, [pid, , rss]) => sum + (owned.has(pid) ? rss : 0), 0),
    processes: owned.size, hostKiB: processes.find(([pid]) => pid === host.pid)?.[2] };
}
const fixture = String.raw`import os, signal, sys, termios, tty
fd = sys.stdin.fileno()
tty.setraw(fd)
count = 0
def size(*args):
    columns, rows = os.get_terminal_size(fd)
    os.write(1, ('SIZE %dx%d\r\n' % (columns, rows)).encode())
signal.signal(signal.SIGWINCH, size)
os.write(1, b'READY\r\n\x1b_Ga=T,f=32,s=1,v=1,c=4,r=2,i=7,q=2;/wAA/w==\x1b\\')
line = bytearray()
while True:
    byte = os.read(fd, 1)
    if not byte:
        break
    if byte in (b'\r', b'\n'):
        count += 1
        os.write(1, ('INPUT %d ' % count).encode() + line + b'\r\n')
        line.clear()
    else:
        line.extend(byte)
`;

try {
  await writeFile(join(directory, 'token'), token, { mode: 0o600 });
  await writeFile(join(directory, 'pty.py'), fixture);
  await writeFile(join(directory, 'browser.json'), '{}');
  host = spawn(resolve(args[1]), ['--port', '0', '--token-file', join(directory, 'token'),
    '--max-columns', '280', '--max-rows', '140', '--max-input-bytes', '8192', '--', 'python3', join(directory, 'pty.py')],
    { detached: true, stdio: ['ignore', 'pipe', 'pipe'] });
  const url = await new Promise((accept, reject) => {
    let stdout = '', stderr = '';
    const deadline = setTimeout(() => reject(new Error(`Host startup deadline: ${stderr}`)), 15_000);
    const finish = value => { clearTimeout(deadline); accept(value); };
    host.stdout.on('data', chunk => {
      stdout += chunk;
      const match = stdout.match(/http:\/\/127\.0\.0\.1:\d+\/live\.html/);
      if (match) finish(match[0]);
    });
    host.stderr.on('data', chunk => { stderr += chunk; });
    host.once('error', error => { clearTimeout(deadline); reject(error); });
    host.once('exit', code => { clearTimeout(deadline); reject(new Error(`Host exited ${code}: ${stderr}`)); });
  });
  const replaySource = (await readFile(new URL('./replay.mjs', import.meta.url), 'utf8')).split('\nif (typeof process')[0].replace(/^export /gm, '');
  for (const [engine, executable] of [['chrome', process.env.CHROMIUM || '/usr/bin/chromium'], ['firefox', process.env.FIREFOX || '/usr/bin/firefox']]) {
    const session = `te-browser-${process.pid}-${engine}`;
    const common = ['--config', join(directory, 'browser.json'), '--session', session, '--engine', engine, '--executable-path', executable, '--json'];
    sessions.push(common);
    const browser = async (...command) => {
      let stdout;
      try {
        ({ stdout } = await exec('agent-browser', [...common, ...command], { timeout: 35_000, maxBuffer: 8 * 1024 * 1024 }));
      } catch (error) {
        if (!error.stdout?.startsWith('{')) throw new Error(`agent-browser ${command[0]} failed: ${error.stderr || error.code}`);
        stdout = error.stdout;
      }
      const result = JSON.parse(stdout);
      if (!result.success) throw new Error(`${command[0]}${command[0] === 'wait' ? ` ${command.slice(1).join(' ')}` : ''}: ${result.error}`);
      return result.data;
    };
    const evaluate = async script => (await browser('eval', '-b', Buffer.from(script).toString('base64'))).result;
    try {
      await browser('open', new URL('/index.html', url).href);
      await browser('wait', '--fn', '!document.querySelector("#load").disabled');
      report[engine] = { offline: await evaluate(`(async()=>{${replaySource}\nreturn (${checkOffline.toString()})(runChecks,runLiveChecks);})()`) };
      await browser('fill', '#source', '{"version":2,"width":40,"height":4}\n[0,"o","replay-browser"]\n[0.1,"o","-done"]');
      await browser('click', '#load');
      await browser('fill', '#seek', '100');
      await browser('wait', '--fn', 'document.querySelector("#text").textContent.includes("replay-browser-done")');
      await browser('click', '#reset');
      await browser('wait', '--fn', '!document.querySelector("#text").textContent.includes("-done")');
      report[engine].offline.uiReplay = 'load, seek, rewind passed';
      await browser('open', url);
      await browser('wait', '--fn', '!document.querySelector("#connect").disabled');
      report[engine].interactive = await evaluate(`(${checkInteractive.toString()})(${JSON.stringify(token)})`);
      await evaluate('window.__checkSockets=[]; window.WebSocket=class extends WebSocket { constructor(...args) { super(...args); window.__checkSockets.push(this); } }; true');
      const diagnostics = JSON.parse((await exec('agent-browser', [...common, 'session', 'info'], { timeout: 3000 })).stdout).data;
      const resources = [];
      for (let cycle = 0; cycle < 3; cycle++) {
        await browser('fill', '#token', token);
        await browser('click', '#connect');
        await browser('wait', '--fn', 'document.querySelector("#status").textContent === "Read-only"');
        await browser('click', '#claim');
        await browser('wait', '--fn', 'document.querySelector("#status").textContent === "Writer"');
        const marker = `native-${engine}-${cycle}`;
        await browser('type', '#input', marker);
        await browser('press', 'Enter');
        await browser('wait', '--fn', `document.querySelector("#terminal").textContent.includes(${JSON.stringify(marker)})`);
        await browser('wait', '--fn', 'document.querySelector("#receipt").textContent === "Input: written · 0 pending"');
        await browser('fill', '#columns', '76');
        await browser('fill', '#rows', '20');
        await browser('click', '#resize');
        await browser('wait', '--fn', 'document.querySelector("#terminal").dataset.columns === "76" && document.querySelector("#terminal").dataset.rows === "20"');
        if (cycle === 2 && process.env.BROWSER_EVIDENCE_DIR) {
          const screenshot = join(resolve(process.env.BROWSER_EVIDENCE_DIR), `${engine}.png`);
          await browser('screenshot', screenshot);
          report[engine].screenshot = screenshot;
        }
        if (cycle === 1) await evaluate('window.__checkSockets.at(-1).close(1000, "compatibility-drop"); true');
        else await browser('click', '#disconnect');
        await browser('wait', '--fn', 'document.querySelector("#status").textContent === "Disconnected" && document.querySelector("#terminal").childElementCount === 0');
        resources.push(await resourceSample(diagnostics.pid));
      }
      report[engine].interactive.nativeUiCycles = 3;
      report[engine].interactive.releasedResources = resources;
      if (Math.max(...resources.map(sample => sample.browserTreeKiB)) - Math.min(...resources.map(sample => sample.browserTreeKiB)) > 64 * 1024) {
        throw new Error(`Released browser memory did not plateau within 64 MiB: ${JSON.stringify(resources)}`);
      }
      if (Math.max(...resources.map(sample => sample.hostKiB)) - Math.min(...resources.map(sample => sample.hostKiB)) > 8 * 1024) {
        throw new Error(`Released host memory did not plateau within 8 MiB: ${JSON.stringify(resources)}`);
      }
      report[engine].pageErrors = (await browser('errors')).errors;
      if (engine === 'firefox') {
        await browser('fill', '#token', token);
        await browser('click', '#connect');
        await browser('wait', '--fn', 'document.querySelector("#status").textContent === "Read-only"');
        await writeFile(join(directory, 'token'), randomBytes(32).toString('hex'));
        await browser('wait', '--fn', 'document.querySelector("#status").textContent === "Disconnected"');
        await browser('fill', '#token', token);
        await browser('click', '#connect');
        await browser('wait', '--fn', 'document.querySelector("#status").textContent === "Disconnected" && document.querySelector("#notice").textContent.includes("Attachment refused")');
        report[engine].interactive.tokenRevocation = 'active peer closed; old capability refused';
      }
    } catch (error) {
      report[engine] = { ...report[engine], error: error.message };
      process.exitCode = 1;
    } finally {
      await browser('close').catch(() => {});
    }
  }
  console.log(JSON.stringify(report, null, 2));
} finally {
  for (const common of sessions) await exec('agent-browser', [...common, 'close'], { timeout: 5_000 }).catch(() => {});
  if (host && host.exitCode === null) {
    const stopped = new Promise(accept => host.once('exit', accept));
    try { process.kill(-host.pid, 'SIGKILL'); } catch (error) { if (error.code !== 'ESRCH') throw error; }
    await stopped;
  }
  await rm(directory, { recursive: true, force: true });
}
