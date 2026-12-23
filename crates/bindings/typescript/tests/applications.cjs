'use strict';
const assert = require('node:assert/strict');
const { spawnSync } = require('node:child_process');
const te = require(process.env.TERMINAL_ENGINE_NODE_PACKAGE || '..');

async function result(operation) {
  const wait = await operation;
  try { return await wait.result(); } finally { await wait.dispose(); }
}
async function main() {
  const available = spawnSync('vim', ['--version'], { stdio: 'ignore' });
  if (available.error?.code === 'ENOENT') {
    console.log('Vim application check skipped: vim is not installed');
    return;
  }
  if (available.error) throw available.error;
  const session = await te.Session.spawn('vim',
    ['-Nu', 'NONE', '-n', '-i', 'NONE', '-c', "echo 'vim-sdk-ready'"], 80, 24, null);
  try {
    const ready = await result(session.wait_text('vim-sdk-ready', 3000));
    assert.equal(ready.alive, true);
    await session.resize(100, 30);
    const receipt = await session.send(Buffer.from(':q!\r'), null);
    await receipt.dispose();
    const final = await result(session.wait_exit(3000));
    assert.equal(final.exit_code, 0);
    assert.equal(final.output_drained, true);
    assert.equal(final.alive, false);
  } finally {
    try { await session.shutdown(); } finally { await session.dispose(); }
  }
  console.log('Installed Node Vim application passed');
}
main().catch(error => { console.error(error); process.exitCode = 1; });
