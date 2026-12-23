#!/usr/bin/env node
'use strict';
const { Session } = require('./dist/index.js');

async function withSession(program, args, action) {
  const session = await Session.spawn(program, args, 80, 24, null);
  try {
    return await action(session);
  } finally {
    try { await session.shutdown(); } finally { await session.dispose(); }
  }
}

async function result(started) {
  const operation = await started;
  try { return await operation.result(); } finally { await operation.dispose(); }
}

async function local() {
  const script = "stty -echo; printf 'ready\\n'; IFS= read -r line; printf 'reply:%s\\n' \"$line\"";
  await withSession('/bin/sh', ['-c', script], async session => {
    await result(session.wait_text('ready', 3000));
    const receipt = await session.send(Buffer.from('node-package\n'), null);
    await receipt.dispose();
    const final = await result(session.wait_exit(3000));
    if (!final.text.includes('reply:node-package') || final.exit_code !== 0) {
      throw new Error('Local PTY exchange failed');
    }
    console.log(final.text.trimEnd());
  });
}

async function run(program, args) {
  await withSession(program, args, async session => {
    const final = await result(session.wait_exit(30000));
    console.log(final.text.trimEnd());
    process.exitCode = final.exit_code ?? 1;
  });
}

async function main() {
  const [command, program, ...args] = process.argv.slice(2);
  if (command === 'local' && !program) await local();
  else if (command === 'run' && program) await run(program, args);
  else throw new Error('Usage: terminal-engine-node local | run PROGRAM [ARGUMENT...]');
}
main().catch(error => { console.error(error); process.exitCode = 1; });
