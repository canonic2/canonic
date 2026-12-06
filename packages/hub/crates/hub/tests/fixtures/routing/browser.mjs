// Opens one URL in a disposable headless Chrome profile and prints #out once the page settles.
// Usage: node browser.mjs CHROME URL [DEADLINE_MS]
import { spawn } from 'node:child_process';
import fs from 'node:fs';
import os from 'node:os';
import path from 'node:path';

const [chrome, url, deadlineMs = '30000', handover] = process.argv.slice(2);
const profile = fs.mkdtempSync(path.join(os.tmpdir(), 'hub-browser-'));
const browser = spawn(chrome, [
  '--headless=new', '--disable-gpu', '--no-first-run', '--no-default-browser-check',
  '--disable-extensions', `--user-data-dir=${profile}`, '--remote-debugging-port=0', 'about:blank',
], { stdio: 'ignore' });
const deadline = Date.now() + Number(deadlineMs);
let finishing = false;
const finish = (code, text) => {
  if (finishing) return;
  finishing = true;
  process.stdout.write(`${text}\n`);
  const cleanup = () => {
    fs.rmSync(profile, { recursive: true, force: true });
    process.exit(code);
  };
  if (browser.exitCode !== null || browser.signalCode !== null) return cleanup();
  browser.once('exit', cleanup);
  browser.kill('SIGKILL');
};
process.on('SIGTERM', () => finish(1, 'browser_cancelled'));
setTimeout(() => finish(1, 'browser_error: deadline expired'), Number(deadlineMs));
const pause = (ms) => new Promise((resolve) => setTimeout(resolve, ms));

try {
  let port;
  while (!port) {
    if (Date.now() > deadline) throw new Error('browser did not start');
    try {
      port = fs.readFileSync(path.join(profile, 'DevToolsActivePort'), 'utf8').split('\n')[0];
    } catch {
      await pause(50);
    }
  }
  const targets = await (await fetch(`http://127.0.0.1:${port}/json/list`)).json();
  const socket = new WebSocket(targets.find((target) => target.type === 'page').webSocketDebuggerUrl);
  await new Promise((resolve, reject) => {
    socket.onopen = resolve;
    socket.onerror = reject;
  });
  let next = 0;
  const pending = new Map();
  socket.onmessage = (event) => {
    const message = JSON.parse(event.data);
    pending.get(message.id)?.(message);
    pending.delete(message.id);
  };
  const call = (method, params = {}) => new Promise((resolve) => {
    next += 1;
    pending.set(next, resolve);
    socket.send(JSON.stringify({ id: next, method, params }));
  });
  await call('Page.navigate', { url });
  let previous;
  for (;;) {
    if (Date.now() > deadline) throw new Error('page did not settle');
    const result = await call('Runtime.evaluate', {
      // Pages without #out (such as gateway errors) report their body text instead.
      expression: "document.getElementById('out')?.textContent ?? (document.readyState === 'complete' && location.protocol === 'http:' ? JSON.stringify({body: document.body?.innerText ?? '', href: location.href}) : 'pending')",
      returnByValue: true,
    });
    const value = result.result?.result?.value;
    // A body-only page must stay unchanged across polls, so a document seen
    // between navigation steps cannot be reported as the final page.
    const settled = value && value !== 'pending' && (!value.startsWith('{"body"') || value === previous);
    if (settled) {
      if (handover) {
        const ready = path.join(handover, 'ready.json');
        if (!fs.existsSync(ready)) fs.writeFileSync(ready, value);
        if (!fs.existsSync(path.join(handover, 'finish'))) {
          await pause(100);
          continue;
        }
        const final = await call('Runtime.evaluate', {
          expression: "(async () => ({...JSON.parse(document.getElementById('out').textContent), after: await fetch('/whoami').then(r => r.text())}))()",
          awaitPromise: true, returnByValue: true,
        });
        finish(0, JSON.stringify(final.result.result.value));
        break;
      }
      finish(0, value);
      break;
    }
    previous = value;
    await pause(100);
  }
} catch (error) {
  finish(1, `browser_error: ${error.message}`);
}
