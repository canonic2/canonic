import assert from 'node:assert/strict';
import { spawn } from 'node:child_process';
import { once } from 'node:events';
import fs from 'node:fs';
import path from 'node:path';
import test from 'node:test';
import { pathToFileURL } from 'node:url';

import { initializeReply, temporary } from './fixtures.test-helper.mjs';
import { checkMcpServer } from './mcp.mjs';

const REPLY = initializeReply('acme', '1.2.3');

/** A server written as a shell script, in a folder the test owns. */
function server(t, script) {
  const root = temporary(t);
  const binary = path.join(root, 'acme');
  fs.writeFileSync(binary, `#!/bin/sh\n${script}\n`, { mode: 0o755 });
  return { root, binary };
}

/** Checks `binary` in a separate Node process, which must end by itself. */
function checkInProcess(t, binary, timeout, interruptOnStart = false) {
  const module = pathToFileURL(path.join(import.meta.dirname, 'mcp.mjs')).href;
  const child = spawn(process.execPath, ['--input-type=module', '--eval', `
    import { checkMcpServer } from ${JSON.stringify(module)};
    const pending = checkMcpServer(${JSON.stringify(binary)}, [], { timeout: ${timeout} });
    if (${interruptOnStart}) process.emit('SIGINT');
    await pending.catch(error => { console.log(error.message); process.exitCode = 1; });`],
  { stdio: ['ignore', 'pipe', 'inherit'] });
  t.after(() => child.kill('SIGKILL'));
  let output = '';
  child.stdout.setEncoding('utf8').on('data', text => { output += text; });
  const closed = once(child, 'close', { signal: AbortSignal.timeout(10_000) }).then(([status]) => ({ status, output }));
  return { child, closed };
}

const readPids = root => fs.readFileSync(path.join(root, 'pids'), 'utf8').trim().split(' ').map(Number);

const running = pid => {
  try {
    process.kill(pid, 0);
    return true;
  } catch {
    return false;
  }
};

async function until(condition) {
  const deadline = Date.now() + 5000;
  while (!condition() && Date.now() < deadline) await new Promise(resolve => setTimeout(resolve, 20));
  assert.ok(condition(), String(condition));
}

test('a server that completes the handshake reports its identity from its own empty state', async t => {
  const { root, binary } = server(t, `
read -r request
case "$request" in *'"method":"initialize"'*) ;; *) exit 5 ;; esac
[ "$*" = 'mcp serve' ] || exit 6
[ "$HOME" = "$TMPDIR" ] && [ -z "$ACME_STATE" ] || exit 7
[ -z "$(ls -A)" ] || exit 8
echo "$HOME" > "$(dirname "$0")/state"
echo '${REPLY}'
read -r ready
case "$ready" in *'"method":"notifications/initialized"'*) ;; *) exit 9 ;; esac`);
  const env = { ...process.env, ACME_STATE: root };
  assert.deepEqual(await checkMcpServer(binary, ['mcp', 'serve'], { env }), { name: 'acme', version: '1.2.3' });
  assert.equal(fs.existsSync(fs.readFileSync(path.join(root, 'state'), 'utf8').trim()), false, 'the state is removed');
});

test('a server that fails, refuses or prints other text fails the check', async t => {
  for (const [script, expected] of [
    ['echo "no catalog" >&2; exit 3', /status 3: no catalog/],
    [`echo '{"jsonrpc":"2.0","id":1,"error":{"code":-32600,"message":"refused"}}'`, /did not answer initialize: refused/],
    [`echo '{"jsonrpc":"2.0","id":1,"result":{"serverInfo":{"name":"acme","version":"1.2.3"}}}'`, /reply is incomplete/],
    [`echo 'Starting Acme'; echo '${REPLY}'`, /not JSON: Starting Acme/],
    ['exit 0', /did not answer initialize/],
  ]) {
    await assert.rejects(checkMcpServer(server(t, script).binary, []), expected, script);
  }
  await assert.rejects(checkMcpServer(path.join(temporary(t), 'absent'), []), /startup check: spawn .* ENOENT/);
});

const HANGS = `
sleep 60 &
echo "$$ $!" > "$(dirname "$0")/pids"
echo '${REPLY}'
wait`;

test('a server that does not stop in time is stopped with the processes it started', async t => {
  const { root, binary } = server(t, HANGS);
  await assert.rejects(checkMcpServer(binary, [], { timeout: 1000 }), /within 1 seconds/);
  const pids = readPids(root);
  assert.equal(pids.length, 2);
  await until(() => !pids.some(running));
});

test('an interruption before the spawn notification cancels the check', async t => {
  const { binary } = server(t, HANGS);
  const { status, output } = await checkInProcess(t, binary, 2000, true).closed;
  assert.equal(status, 1);
  assert.match(output, /it was interrupted/);
});

test('interrupting the check stops the server', async t => {
  const { root, binary } = server(t, HANGS);
  const { child, closed } = checkInProcess(t, binary, 60_000);
  await until(() => fs.existsSync(path.join(root, 'pids')) && readPids(root).length === 2);
  child.kill('SIGINT');
  const { status, output } = await closed;
  assert.equal(status, 1);
  assert.match(output, /it was interrupted/);
  const pids = readPids(root);
  await until(() => !pids.some(running));
});

test('a process that left the group cannot hold the check open through its output', async t => {
  const { root, binary } = server(t, `
"${process.execPath}" -e '
  const child = require("node:child_process").spawn("sleep", ["15"], { detached: true, stdio: "inherit" });
  require("node:fs").writeFileSync(process.argv[1], String(child.pid));
  child.unref();
' "$(dirname "$0")/pids"
echo '${REPLY}'`);
  const { status, output } = await checkInProcess(t, binary, 2000).closed;
  process.kill(readPids(root)[0], 'SIGKILL');
  assert.equal(status, 1);
  assert.match(output, /within 2 seconds/);
});
