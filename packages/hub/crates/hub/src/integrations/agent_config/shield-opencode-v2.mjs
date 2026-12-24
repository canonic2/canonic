// Shield owned OpenCode plugin; protocol 1.
import { spawn } from 'node:child_process';

const LIMITS = Object.freeze({ stdout: 4_194_304, stderr: 65_536 });

/** Bounded direct-child transport failure, with no native diagnostics or payload. */
class ProcessTransportError extends Error {
  constructor(code) { super('Shield process transport failed'); this.name = 'ProcessTransportError'; this.code = code; }
}

/** Owns one direct child; it does not launch host tools or authorize operations. */
async function transport(captured, validate) {
  const { binary, args, timeoutMs, signal, input, expected, env } = captured;
  const stdoutLimit = captured.stdoutLimit ?? LIMITS.stdout;
  if (!Number.isSafeInteger(stdoutLimit) || stdoutLimit < 0 || stdoutLimit > LIMITS.stdout) throw new ProcessTransportError('output-limit');
  if (signal?.aborted) throw new ProcessTransportError('cancelled');
  return new Promise((resolve, reject) => {
    let child;
    try { child = spawn(binary, args, { shell: false, stdio: ['pipe', 'pipe', 'pipe'], windowsHide: true, ...(env === undefined ? {} : { env }) }); }
    catch { reject(new ProcessTransportError('spawn-failed')); return; }
    let failure;
    let finished = false;
    let stdoutSize = 0;
    let stderrSize = 0;
    const chunks = [];
    const timers = new Set();
    const timer = (fn, ms) => { const handle = setTimeout(fn, ms); timers.add(handle); };
    const finish = (error, value) => {
      if (finished) return;
      finished = true;
      for (const handle of timers) clearTimeout(handle);
      signal?.removeEventListener('abort', abort);
      if (error) reject(new ProcessTransportError(error)); else resolve(value);
    };
    const fail = code => {
      if (failure || finished) return;
      failure = code;
      child.stdin.destroy(); child.stdout.destroy(); child.stderr.destroy();
      child.kill('SIGTERM');
      timer(() => {
        child.kill('SIGKILL');
        timer(() => { child.unref(); finish('termination-failed'); }, 250);
      }, 250);
    };
    const abort = () => fail('cancelled');
    child.on('error', () => fail('spawn-failed'));
    child.stdin.on('error', () => fail('input-write'));
    child.stdout.on('error', () => fail('invalid-response'));
    child.stderr.on('error', () => fail('invalid-response'));
    child.stdout.on('data', chunk => {
      stdoutSize += chunk.length;
      if (stdoutSize > stdoutLimit) fail('output-limit'); else chunks.push(chunk);
    });
    child.stderr.on('data', chunk => { stderrSize += chunk.length; if (stderrSize > LIMITS.stderr) fail('output-limit'); });
    child.on('close', (code, terminationSignal) => {
      if (failure) { finish(failure); return; }
      if (terminationSignal || ![0, 2].includes(code)) { finish('process-exit'); return; }
      try { finish(null, validate(Buffer.concat(chunks), code, expected)); }
      catch { finish('invalid-response'); }
    });
    signal?.addEventListener('abort', abort, { once: true });
    timer(() => fail('timeout'), timeoutMs);
    if (signal?.aborted) abort(); else child.stdin.end(input);
  });
}

// Check wire properties that JSON.parse would otherwise discard or leave unbounded.
function parseJSON(bytes) {
  // Preserve a BOM so JSON.parse rejects it rather than silently stripping it.
  const source = new TextDecoder('utf-8', { fatal: true, ignoreBOM: true }).decode(bytes);
  const stack = [];
  for (let i = 0; i < source.length; i++) {
    const char = source[i];
    if (char === '"') {
      const start = i++;
      for (; i < source.length && source[i] !== '"'; i++) {
        if (source[i] === '\\') i++;
      }
      const value = JSON.parse(source.slice(start, i + 1));
      if (!value.isWellFormed()) throw Error('invalid JSON Unicode string');
      let next = i + 1;
      while (next < source.length && ' \t\r\n'.includes(source[next])) next++;
      if (source[next] === ':') {
        const frame = stack.at(-1);
        if (!frame?.keys || frame.keys.has(value)) throw Error('invalid JSON object key');
        frame.keys.add(value);
      }
    } else if (char === '{' || char === '[') {
      if (stack.length === 128) throw Error('JSON nesting limit');
      stack.push({ close: char === '{' ? '}' : ']', keys: char === '{' ? new Set() : null });
    } else if (char === '}' || char === ']') {
      if (stack.pop()?.close !== char) throw Error('invalid JSON container');
    }
  }
  // The scan owns duplicate keys and depth; the native parser owns JSON grammar.
  return JSON.parse(source);
}

// Shield's owned OpenCode plugin. Tool execution remains with the host.
// OpenCode 1 calls `server`; OpenCode 2 calls `setup`.
import { isAbsolute } from 'node:path';

const VERSION = 1;
const HARMLESS = new Set(['todowrite', 'todoread']);
const text = (value, limit) => typeof value === 'string' && value.length <= limit && !value.includes('\0');
const object = value => value !== null && typeof value === 'object' && !Array.isArray(value);

function reply(bytes, exit, expected) {
  const value = parseJSON(bytes);
  // Empty before defers to host permissions. Empty after acknowledges a skipped observation.
  if (exit === 0 && object(value) && Object.keys(value).length === 0) return null;
  if (exit !== 0 || !object(value) || Object.keys(value).length !== 4
    || !['protocol_version','event','decision','reason'].every(key => Object.hasOwn(value,key))
    || value.protocol_version !== VERSION || value.event !== expected.event
    || !text(value.reason,65_536)
    || !(expected.event === 'tool.execute.before' ? ['allow','ask','deny'] : ['observed']).includes(value.decision)) throw Error('Invalid Shield plugin result');
  return value;
}

function immutable(value) {
  const pending = [value];
  while (pending.length) {
    const current = pending.pop();
    if (current === null || typeof current !== 'object') continue;
    for (const child of Object.values(current)) pending.push(child);
    Object.freeze(current);
  }
  return value;
}

// Runs one Shield check for an instance directory. `extra` carries the fields
// only OpenCode 2 supplies.
function checker(directory) {
  if (!text(directory,4096) || !isAbsolute(directory)) throw Error('Shield requires an absolute OpenCode instance directory');
  return async (event,input,args,extra={}) => {
    if (!object(input) || !text(input.tool,256) || !text(input.sessionID,4096) || !input.sessionID
      || !text(input.callID,4096) || !input.callID || !object(args)) throw Error('Invalid OpenCode tool context');
    // Config callbacks are mutable and do not prove the host's eventual shell
    // launch. Bash/Zsh also source startup state before evaluating the source.
    const envelope = {protocol_version:VERSION,hook_event_name:event,cwd:directory,tool:input.tool,sessionID:input.sessionID,callID:input.callID,arguments:args,shell:null,...extra};
    const bytes = Buffer.from(JSON.stringify(envelope));
    if (bytes.length > 8*1024*1024) throw Error('OpenCode tool input exceeds Shield limit');
    const captured = parseJSON(bytes);
    const result = await transport({binary:'shield',args:['__internal','native-hook','--project',directory,'--agent','opencode','--event',event],timeoutMs:10_000,input:bytes,expected:{event}},reply);
    return {result,args:captured.arguments};
  };
}

async function before(check,...call) {
  try { return await check('tool.execute.before',...call); }
  catch { throw Error('Shield could not verify this OpenCode request. Diagnose the project before retrying.'); }
}

// Optional observation failure cannot change or pretend to undo the tool
// result. The core retains missing completion/correlation evidence.
async function after(check,...call) {
  try { await check('tool.execute.after',...call); }
  catch { console.error('Shield completion history unavailable; outcome remains unverified.'); }
}

// Later host plugins share this object. Bind execution to the evaluated
// snapshot; subsequent transforms must throw or leave it intact.
const bind = (target,key,args) => Object.defineProperty(target,key,{value:immutable(args),enumerable:true,writable:false,configurable:false});

async function server(context) {
  const check = checker(context?.directory);
  return {
    'tool.execute.before': async (input,output) => {
      if (HARMLESS.has(input?.tool)) return;
      const {result,args} = await before(check,input,output?.args);
      if (result === null) return;
      if (result.decision !== 'allow') throw Error(result.reason || 'Shield withheld this request; native approval is unavailable.');
      bind(output,'args',args);
    },
    'tool.execute.after': async input => {
      if (!HARMLESS.has(input?.tool)) await after(check,input,input?.args);
    },
  };
}

// The OpenCode 2 tools Shield decides from their own input. The host then
// passes them to the permission hook, where an Ask becomes its prompt.
const CHECKED = new Set(['shell','read','write','edit','glob','grep','webfetch','websearch']);
// Other tools, such as `patch` and scripts run by `execute`, are decided from
// the files and addresses the permission hook reports for them.
const REPORTED = {
  edit: path => ['write',{path,content:''}],
  read: path => ['read',{path}],
  webfetch: url => ['webfetch',{url}],
};

async function setup(context) {
  // Later OpenCode 1 releases also call `setup`, without the version 2 context;
  // `server` covers them.
  if (context?.location === undefined) return;
  const check = checker(context.location.directory);
  const asks = new Map();
  const unchecked = new Set();
  let reports = 0;
  // Sessions share this plugin, and their call IDs can repeat.
  const key = (session,id) => JSON.stringify([session,id]);
  const details = event => {
    const {namespace} = event.info?.options ?? {};
    return {host_version:2,...(namespace === undefined ? {} : {mcp:{alias:namespace,tool:event.info.name}})};
  };
  const call = event => ({tool:event?.tool,sessionID:event?.sessionID,callID:event?.id});

  await context.tool.hook('execute.before', async event => {
    const id = key(event?.sessionID,event?.id);
    const extra = details(event);
    const checked = CHECKED.has(event.tool);
    if (!checked && extra.mcp === undefined) { unchecked.add(id); return; }
    const {result,args} = await before(check,call(event),event.input,extra);
    if (result?.decision === 'deny') throw Error(result.reason || 'Shield withheld this request.');
    if (result?.decision === 'ask') asks.set(id,{session:event.sessionID,action:event.tool === 'write' ? 'edit' : event.tool,script:event.codemode === true,reason:result.reason});
    if (checked || result !== null) bind(event,'input',args);
  });

  await context.permission.hook('evaluate', async event => {
    // A call outside the project is evaluated twice; decide once, on the call.
    if (event.effect === 'deny' || event.action === 'external_directory') return;
    const id = key(event.sessionID,event.source?.id);
    // Calls from a script carry the script's ID here instead of their own.
    const ask = asks.get(id) ?? (unchecked.has(id) ? [...asks.values()].find(ask => ask.script && ask.session === event.sessionID && ask.action === event.action) : undefined);
    let {effect,message} = ask ? {effect:'ask',message:ask.reason} : event;
    const request = REPORTED[event.action];
    if (request && unchecked.has(id)) {
      try {
        for (const resource of event.resources) {
          const [tool,args] = request(resource);
          const {result} = await before(check,{tool,sessionID:event.sessionID,callID:`${event.source.id}:${++reports}`},args,{host_version:2});
          if (result === null || result.decision === 'allow') continue;
          ({decision:effect,reason:message} = result);
          if (effect === 'deny') break;
        }
      } catch (error) { effect = 'deny'; message = error.message; }
    }
    if (effect !== event.effect) { event.effect = effect; event.message = message; }
  });

  await context.tool.hook('execute.after', async event => {
    const id = key(event?.sessionID,event?.id);
    asks.delete(id);
    if (unchecked.delete(id)) return;
    await after(check,call(event),event?.input,{...details(event),failed:event?.status === 'error'});
  });
}

export default {id:'shield',setup,server};
