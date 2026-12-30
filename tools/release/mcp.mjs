// Starts a candidate's MCP server once, with its own empty state, and requires
// it to answer `initialize` and stop when its input ends.

import { spawn, spawnSync } from 'node:child_process';
import { once } from 'node:events';
import fs from 'node:fs';
import os from 'node:os';
import path from 'node:path';

const INITIALIZE = {
  jsonrpc: '2.0', id: 1, method: 'initialize', params: {
    protocolVersion: '2025-06-18', capabilities: {}, clientInfo: { name: 'release-install', version: '1' },
  },
};
const HANDSHAKE = [INITIALIZE, { jsonrpc: '2.0', method: 'notifications/initialized' }]
  .map(message => `${JSON.stringify(message)}\n`).join('');

/** What a program needs from the host to start. The rest could name this user's state. */
const HOST_VARIABLES = new Set(['PATH', 'PATHEXT', 'SYSTEMROOT', 'WINDIR', 'COMSPEC']);

/** The most characters kept of each output stream, far above any valid reply. */
const MAX_OUTPUT = 1024 * 1024;

function isolatedEnvironment(env, state) {
  const host = Object.entries(env).filter(([name]) => HOST_VARIABLES.has(name.toUpperCase()));
  const folders = ['HOME', 'USERPROFILE', 'APPDATA', 'LOCALAPPDATA', 'TMPDIR', 'TMP', 'TEMP'];
  return Object.fromEntries([...host, ...folders.map(name => [name, state])]);
}

/**
 * Stops the server and the processes it started. On Windows, a process that
 * outlives an already exited server can no longer be found through it.
 */
function stopTree(child) {
  if (process.platform === 'win32') {
    if (child.exitCode === null) {
      spawnSync('taskkill', ['/PID', String(child.pid), '/T', '/F'], { stdio: 'ignore' });
      child.kill('SIGKILL');
    }
    return;
  }
  try {
    process.kill(-child.pid, 'SIGKILL');
  } catch (error) {
    // The group is gone, or macOS finds only exited processes in it.
    if (!['ESRCH', 'EPERM'].includes(error.code)) throw error;
  }
}

/** Starts the server, sends it `input` and returns everything it printed once it has stopped. */
async function converse(binary, args, { input, timeout, ...options }) {
  // Its own process group, so stopping it reaches the processes it started. The
  // terminal's Ctrl-C doesn't reach that group, so an interruption stops it here.
  const interruption = new AbortController();
  const interrupt = () => interruption.abort();
  const signals = ['SIGINT', 'SIGTERM'];
  // The server can start work before Node reports the spawn event.
  for (const name of signals) process.on(name, interrupt);
  try {
    const child = spawn(binary, args, { ...options, detached: process.platform !== 'win32', windowsHide: true });
    await once(child, 'spawn');
    return await exchange(child, input, timeout, interruption.signal);
  } finally {
    for (const name of signals) process.off(name, interrupt);
  }
}

async function exchange(child, input, timeout, interruption) {
  const output = { stdout: '', stderr: '' };
  for (const name of ['stdout', 'stderr']) {
    child[name].setEncoding('utf8').on('data', text => { output[name] = (output[name] + text).slice(0, MAX_OUTPUT); });
  }
  // A server that exits without reading breaks the pipe; its exit status says why.
  child.stdin.on('error', () => {});
  child.stdin.end(input);
  try {
    const [status, signal] = await once(child, 'close', {
      signal: AbortSignal.any([AbortSignal.timeout(timeout), interruption]),
    });
    if (status !== 0) throw new Error(`it stopped with ${signal ?? `status ${status}`}: ${output.stderr.trim().slice(0, 500)}`);
    return output.stdout;
  } catch (error) {
    if (error.name !== 'AbortError') throw error;
    const reason = interruption.aborted ? 'it was interrupted' : `it did not answer and stop within ${timeout / 1000} seconds`;
    throw new Error(reason, { cause: error });
  } finally {
    stopTree(child);
    if (child.exitCode === null && child.signalCode === null) await once(child, 'exit');
    // A process that left the group can still hold these open.
    for (const stream of child.stdio) stream.destroy();
  }
}

/** The server's name and version from its `initialize` reply. */
function serverInfo(stdout) {
  const replies = stdout.split('\n').filter(line => line.trim()).map(line => {
    try {
      return JSON.parse(line);
    } catch {
      throw new Error(`it printed a line that is not JSON: ${line.slice(0, 200)}`);
    }
  });
  const reply = replies.find(message => message?.id === INITIALIZE.id);
  if (!reply || reply.error) throw new Error(`it did not answer initialize${reply ? `: ${reply.error.message}` : ''}`);
  const { protocolVersion, capabilities, serverInfo: { name, version } = {} } = reply.result ?? {};
  if (!capabilities || ![protocolVersion, name, version].every(text => text && typeof text === 'string')) {
    throw new Error(`its initialize reply is incomplete: ${JSON.stringify(reply).slice(0, 200)}`);
  }
  return { name, version };
}

/** Runs `binary args` as an MCP server and returns the name and version it reports. */
export async function checkMcpServer(binary, args, { env = process.env, timeout = 30_000 } = {}) {
  const state = fs.mkdtempSync(path.join(os.tmpdir(), 'canonic-mcp-'));
  try {
    return serverInfo(await converse(binary, args, {
      cwd: state, env: isolatedEnvironment(env, state), input: HANDSHAKE, timeout,
    }));
  } catch (error) {
    throw new Error(`The candidate's MCP server failed its startup check: ${error.message}`, { cause: error });
  } finally {
    fs.rmSync(state, { recursive: true, force: true, maxRetries: 5, retryDelay: 100 });
  }
}
