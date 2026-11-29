// A disposable agent and its MCP servers inside a Hub session. No model or user state.
import { spawn } from 'node:child_process';
import { createInterface } from 'node:readline';
import { writeFileSync, readFileSync, existsSync } from 'node:fs';

const [binary, project, mode, userDirectory] = process.argv.slice(2);
if (!binary || !project || !mode || !userDirectory) {
  throw new Error('This fixture requires a binary, project, mode and test-owned user directory.');
}
const child = spawn(binary, ['--project', project, 'mcp', 'serve'], {
  stdio: ['pipe', 'pipe', 'inherit'],
  env: { ...process.env, HUB_TEST_USER_DIR: userDirectory },
});
const owned = [child];
if (mode === 'tree' || mode === 'hold') {
  for (let index = 0; index < 2; index++) {
    owned.push(spawn(binary, ['--project', project, 'mcp', 'serve'], {
      stdio: ['pipe', 'pipe', 'inherit'],
      env: { ...process.env, HUB_TEST_USER_DIR: userDirectory },
    }));
  }
  // The PTY case owns other process groups. Off-terminal exec deliberately
  // keeps its fixture tree inside the supervised group.
  const worker = spawn(process.execPath, ['-e',
    "process.on('SIGTERM',()=>{});process.on('SIGHUP',()=>{});process.send('ready');setInterval(()=>{},1000)"], {
    detached: Boolean(process.stdout.isTTY), stdio: ['ignore', 'inherit', 'inherit', 'ipc'],
  });
  owned.push(worker);
  await new Promise(resolve => worker.once('message', resolve));
  const nested = spawn(binary, ['--project', project, 'process', 'exec', '--workspace', 'acme', '--', process.execPath, '-e',
    "const fs=require('node:fs');fs.writeFileSync('nested-pid.tmp',String(process.pid));fs.renameSync('nested-pid.tmp','nested-pid');setInterval(()=>{},1000)"], {
    stdio: ['ignore', 'inherit', 'inherit'],
    env: { ...process.env, HUB_TEST_USER_DIR: userDirectory },
  });
  owned.push(nested);
  const admitted = Date.now() + 5000;
  let nestedPid;
  while (!Number.isSafeInteger(nestedPid) || nestedPid <= 0) {
    if (existsSync('nested-pid')) {
      nestedPid = Number(readFileSync('nested-pid', 'utf8').trim());
      if (Number.isSafeInteger(nestedPid) && nestedPid > 0) break;
    }
    if (Date.now() > admitted) throw new Error('Nested session did not publish a valid positive PID.');
    await new Promise(resolve => setTimeout(resolve, 20));
  }
  writeFileSync('owned-pids.json', JSON.stringify([...owned.map(process => process.pid), nestedPid]));
  // Give the native ancestry observer a turn before the worker is orphaned.
  await new Promise(resolve => setTimeout(resolve, 200));
}
const pending = new Map();
let sequence = 0;
const send = value => child.stdin.write(`${JSON.stringify(value)}\n`);
const lines = createInterface({ input: child.stdout });
lines.on('line', line => {
  const message = JSON.parse(line);
  if (message.method === 'elicitation/create') {
    writeFileSync('confirmation.json', JSON.stringify(message));
    send({ jsonrpc: '2.0', id: message.id, result: { action: 'accept', content: {} } });
  } else if (pending.has(message.id)) {
    pending.get(message.id)(message);
    pending.delete(message.id);
  }
});
const call = (method, params) => new Promise(resolve => {
  const id = ++sequence;
  pending.set(id, resolve);
  send({ jsonrpc: '2.0', id, method, params });
});
const tool = async (name, args) => {
  const reply = await call('tools/call', { name, arguments: args });
  const envelope = reply.result?.structuredContent;
  if (!envelope?.ok) throw new Error(JSON.stringify(reply));
  return envelope.data;
};
const timeout = setTimeout(() => {
  child.kill();
  process.exitCode = 1;
  lines.close();
}, 20000);
try {
  await call('initialize', {
    protocolVersion: '2025-11-25',
    clientInfo: { name: 'acme-host', version: '1.0' },
    capabilities: { elicitation: { form: {} } },
  });
  send({ jsonrpc: '2.0', method: 'notifications/initialized' });
  await tool('task_update', {
    workspace: 'acme', if_revision: 0, work_status: 'complete', result: 'Verified',
  });
  await tool('task_update', {
    workspace: 'acme', if_revision: 1, result: 'Verified; checkout retained',
  });
  const keep = ['checkout', 'branches', 'data'];
  const close = await tool('workspace_remove', {
    workspace: 'acme', keep, allow_self_stop: mode === 'immediate',
  });
  writeFileSync('close-result.json', JSON.stringify(close));
  if (mode === 'hold') await new Promise(() => {});
  if (mode === 'immediate') {
    // The Hub launcher must signal this host even if the tool reply got here.
    await new Promise(() => {});
  }
  const retry = await tool('workspace_remove', { workspace: 'acme', keep });
  if (!retry.closing) throw new Error('close retry was not accepted');
  const status = await tool('workspace_show', { workspace: 'acme' });
  writeFileSync('closing-status.json', JSON.stringify(status));
  for (const [name, args] of [['process_exec', { command: ['/usr/bin/true'] }], ['process_run', { targets: ['worker'] }]]) {
    const reply = await call('tools/call', { name, arguments: { workspace: 'acme', ...args } });
    if (reply.result?.structuredContent?.ok !== false) throw new Error(`Closing admitted ${name}: ${JSON.stringify(reply)}`);
  }
  // Closing the MCP connection must not cancel the accepted close.
  const exited = new Promise(resolve => child.once('exit', resolve));
  child.stdin.end();
  await exited;
  writeFileSync('final-response.txt', 'Work complete. Hub will close after this session exits.');
} finally {
  clearTimeout(timeout);
  child.stdin.end();
}
// Tree cases deliberately leave servers and an output-holding, TERM-resistant
// worker behind. The external Hub guard must settle them before removing anything.
if (mode === 'tree') process.exit(0);
