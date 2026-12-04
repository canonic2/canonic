import assert from 'node:assert/strict';
import {readFile} from 'node:fs/promises';
import test from 'node:test';
import vm from 'node:vm';

const html = await readFile(new URL('./dashboard.html', import.meta.url), 'utf8');
const source = html.match(/<script>([\s\S]*?)<\/script>/)[1];
function frame() {
  const sent = [], listeners = {}, timers = new Map(), elements = new Map();
  let timerId = 0;
  const element = () => ({textContent:'', disabled:true, children:[], addEventListener(type, fn) {this[type] = fn;}, replaceChildren(...nodes) {this.children = nodes;}});
  const get = id => {if (!elements.has(id)) elements.set(id, element()); return elements.get(id);};
  const parent = {postMessage: (message, origin) => sent.push({message:JSON.parse(JSON.stringify(message)), origin})};
  const window = {parent, addEventListener:(type, fn) => {listeners[type] = fn;}};
  vm.runInNewContext(source, {window, document:{getElementById:get, createElement:element}, setTimeout:fn => {const id = ++timerId; timers.set(id,() => {timers.delete(id); fn();}); return id;}, clearTimeout:id => timers.delete(id)});
  const receive = (message, origin='https://host.example.com', sender=parent) => listeners.message({source:sender, origin, data:{jsonrpc:'2.0', ...message}});
  return {sent,get,receive,timers,listeners};
}
const data = {version:2,ok:true,data:{id:'ws',name:'Feature',state:'stopped',live:false,work:{done:1,total:3},instances:[{kind:'service',target:'web',phase:'ready'}],executions:[{id:'exec',phase:'succeeded'}],dashboard:{arguments:{workspace:'ws',project:'/fixture'},goal:'Ship <script>alert(1)</script>',description:'Details',steps:[{id:'s',status:'in_progress',title:'Review'}],checks:[{id:'c',state:'pending',text:'Tests pass'}],operation:{ok:true,data:{operation:{id:'op',phase:'succeeded'}}}}}};
async function ready(ui, tools=true) {
  ui.receive({id:1,result:{protocolVersion:'2026-01-26',hostCapabilities:tools ? {serverTools:{}} : {}}});
  await Promise.resolve();
  ui.receive({method:'ui/notifications/tool-result',params:{structuredContent:data}});
}
test('dashboard renders workspace data safely and refreshes only the pinned workspace_show read', async () => {
  assert.doesNotMatch(html, /\b(?:fetch|eval)\s*\(|innerHTML|(?:src|href)\s*=\s*['"]https?:/);
  const ui = frame(); await ready(ui);
  assert.equal(ui.get('goal').textContent, data.data.dashboard.goal);
  assert.equal(ui.get('steps').children[0].textContent, 'in_progress: Review');
  assert.equal(ui.get('checks').children[0].textContent, 'pending: Tests pass');
  assert.equal(ui.get('services').children[0].textContent, 'web: ready');
  assert.match(ui.get('operations').children[0].textContent, /op: succeeded/);
  assert.match(ui.get('notice').textContent, /^Work: 1\/3 steps done · Runtime: stopped · Saved observation$/);
  assert.equal(ui.get('refresh').disabled, false);
  const refresh = ui.get('refresh').click();
  const call = ui.sent.at(-1).message;
  assert.deepEqual(call.params, {name:'workspace_show', arguments:{workspace:'ws',project:'/fixture'}});
  assert.equal(ui.get('refresh').disabled,true);
  ui.receive({id:call.id,method:'ping'});
  assert.equal(ui.get('refresh').disabled,true);
  ui.receive({id:call.id,result:{structuredContent:data}});
  await refresh;
  assert.equal(ui.get('refresh').disabled,false);
  assert.equal(ui.timers.size,0);
});
test('other senders, wrong origins and malformed replies cannot settle refresh', async () => {
  const ui = frame(); await ready(ui);
  const refresh = ui.get('refresh').click(), id = ui.sent.at(-1).message.id;
  ui.receive({id,result:{}},'https://other.example.com');
  ui.receive({id,result:{}},'https://host.example.com',{});
  ui.receive({id,error:null});
  assert.equal(ui.get('refresh').disabled,true);
  ui.receive({id,error:{code:-32602,message:'Read refused.'}});
  await refresh;
  assert.match(ui.get('notice').textContent,/Read refused.*previous read/);
  assert.equal(ui.get('refresh').disabled,false);
});
test('timeouts and teardown release pending requests; hosts without tools retain the view', async () => {
  const ui = frame(); await ready(ui);
  const refresh = ui.get('refresh').click();
  for (const timer of ui.timers.values()) timer();
  await refresh;
  assert.match(ui.get('notice').textContent,/timed out/);
  const again = ui.get('refresh').click();
  ui.listeners.pagehide(); await again;
  assert.equal(ui.timers.size,0);
  assert.equal(ui.get('refresh').disabled,true);
  const readonly = frame(); await ready(readonly,false);
  assert.equal(readonly.get('title').textContent,'Feature');
  assert.equal(readonly.get('refresh').disabled,true);
});
