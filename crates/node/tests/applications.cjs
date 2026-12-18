'use strict';
const assert = require('node:assert/strict');
const { spawnSync } = require('node:child_process');
const { Session } = require(process.env.TERMINAL_ENGINE_NODE_PACKAGE || '..');

async function main() {
  const available = spawnSync('vim', ['--version'], { stdio: 'ignore' });
  if (available.error?.code === 'ENOENT') {
    console.log('Vim application check skipped: vim is not installed');
    return;
  }
  if (available.error) throw available.error;
  const session = await Session.spawn({
    program: 'vim',
    arguments: ['-Nu', 'NONE', '-n', '-i', 'NONE', '-c', "echo 'vim-sdk-ready'"],
  });
  try {
    const ready = await session.waitText('vim-sdk-ready', 3000);
    assert.equal(ready.alive, true);
    await session.resize(100, 30);
    await session.send(Buffer.from(':q!\r'));
    const final = await session.waitExit(3000);
    assert.equal(final.exitCode, 0);
    assert.equal(final.outputDrained, true);
    assert.equal(final.alive, false);
  } finally {
    await session.shutdown();
  }
  console.log('Installed Node Vim application passed');
}
main().catch(error => { console.error(error); process.exitCode = 1; });
