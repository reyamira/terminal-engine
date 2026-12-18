#!/usr/bin/env node
'use strict';
const { Session } = require('./index.cjs');

async function local() {
  const session = await Session.spawn({
    program: '/bin/sh',
    arguments: ['-c', "stty -echo; printf 'ready\\n'; IFS= read -r line; printf 'reply:%s\\n' \"$line\""],
  });
  try {
    await session.waitText('ready', 3000);
    await session.send(Buffer.from('node-package\n'));
    const final = await session.waitExit(3000);
    if (!final.text.includes('reply:node-package') || final.exitCode !== 0) {
      throw new Error('Local PTY exchange failed');
    }
    console.log(final.text.trimEnd());
  } finally {
    await session.shutdown();
  }
}

async function run(program, args) {
  const session = await Session.spawn({ program, arguments: args });
  try {
    const final = await session.waitExit(30000);
    console.log(final.text.trimEnd());
    process.exitCode = final.exitCode ?? 1;
  } finally {
    await session.shutdown();
  }
}

async function main() {
  const [command, program, ...args] = process.argv.slice(2);
  if (command === 'local' && !program) await local();
  else if (command === 'run' && program) await run(program, args);
  else throw new Error('Usage: terminal-engine-node local | run PROGRAM [ARGUMENT...]');
}
main().catch(error => { console.error(error); process.exitCode = 1; });
