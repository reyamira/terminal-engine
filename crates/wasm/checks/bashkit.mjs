// Run after build.sh, subset-fonts.py and `npm ci` in example/bashkit: node crates/wasm/checks/bashkit.mjs
// Drives the real Bashkit shell through the mounted terminal, with WebGPU and with the text fallback.
import assert from 'node:assert/strict';
import { launch, server } from './page.mjs';

const wait = 'new Promise(resolve => setTimeout(resolve, 20))';
let browser;
const settle = condition => browser.run(`async () => { for (let attempt = 0; !(${condition}); attempt++) {
  if (attempt === 250) throw new Error('Timed out: ' + document.querySelector('#status')?.textContent); await ${wait}; } }`);
async function session(flags) {
  browser = await launch(flags);
  await browser.open('/bashkit/');
  await settle('window.terminalDemo').catch(error => { throw new Error(`${error.message} ${browser.errors}`); });
  const text = () => browser.run(`() => [...document.querySelector('.terminal-text-mirror').children].map(row => row.textContent.trimEnd()).join('\\n').trimEnd()`);
  const until = async pattern => {
    let value;
    for (let attempt = 0; attempt < 250; attempt++) {
      value = await text();
      if (pattern.test(value)) return value;
      await browser.run(`() => ${wait}`);
    }
    throw new Error(`${pattern} did not appear in:\n${value}`);
  };
  const key = async (name, code, modifiers = 0, extra = {}) => {
    for (const type of ['rawKeyDown', 'keyUp']) await browser.send('Input.dispatchKeyEvent', { type, key: name, windowsVirtualKeyCode: code, modifiers, ...extra });
  };
  const type = value => browser.send('Input.insertText', { text: value });
  const command = async value => { await type(value); await key('Enter', 13); };
  await until(/\$$/);
  return { text, until, key, type, command };
}

try {
  let shell = await session(['--enable-unsafe-webgpu', '--enable-features=Vulkan', '--use-angle=vulkan']);
  await shell.command('for n in 1 2 3; do echo "行 $n"; done | grep -v 2 | sed s/行/line/');
  await shell.until(/\nline 1\nline 3\n\$$/);
  // Bashkit's own line editor: recall the command, erase and interrupt.
  await shell.type('echo 日本x');
  await shell.key('Backspace', 8);
  await shell.key('Enter', 13);
  await shell.until(/\$ echo 日本\n日本\n\$$/);
  await shell.key('ArrowUp', 38);
  await shell.until(/\$ echo 日本$/);
  await shell.key('c', 67, 2);
  await shell.until(/\^C\n\$$/);
  // Output appears while a command runs, and Ctrl+C stops it.
  await shell.command('echo begin; sleep 30; echo end');
  await shell.until(/\nbegin$/);
  await shell.key('c', 67, 2);
  assert(!/\nend/.test(await shell.until(/\nbegin\n\^C\n\$$/)));
  await shell.command('image sample.png');
  await settle('terminalDemo.terminal.framePlacements().length');
  await browser.screenshot('bashkit');
  // A full-screen editor saves into the shell's filesystem.
  await shell.command('vi draft.txt');
  await shell.until(/^~|\n~/);
  await shell.type('iwritten in vi');
  await shell.key('Escape', 27);
  await browser.screenshot('bashkit-vi');
  await shell.command(':wq');
  await shell.until(/\$ vi draft\.txt\n\$$/);
  await shell.command('clear; cat draft.txt; tput cols');
  await shell.until(/written in vi\n/);
  const sizes = await browser.run(`() => [terminalDemo.shell.cols, terminalDemo.shell.rows, terminalDemo.terminal.columns, terminalDemo.terminal.rows]`);
  assert.deepEqual(sizes.slice(0, 2), sizes.slice(2), 'the shell follows the terminal size');
  await shell.command('exit 3');
  await settle(`document.querySelector('#status').textContent.includes('code 3')`);
  assert.deepEqual(browser.errors, []);
  await browser.close();

  shell = await session(['--disable-gpu', '--disable-features=WebGPU,WebGPUService']);
  await shell.command('ls');
  await shell.until(/notes\.txt/);
  assert.deepEqual(browser.errors, []);
  console.log('Bashkit checks passed');
} finally {
  await browser?.close();
  server.close();
}
