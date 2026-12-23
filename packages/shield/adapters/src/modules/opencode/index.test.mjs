import test from 'node:test';
import assert from 'node:assert/strict';
import { mkdtemp, readFile, writeFile, chmod, rm } from 'node:fs/promises';
import { tmpdir } from 'node:os';
import { join } from 'node:path';
import plugin from './index.mjs';

test('OpenCode 1 verifies exact replies for authorization and completion', {skip:process.platform==='win32'}, async t=>{
  const root=await mkdtemp(join(tmpdir(),'shield-opencode-plugin-'));
  const previousPath=process.env.PATH;
  try {
    const binary=join(root,'shield');
    process.env.PATH=`${root}:${previousPath}`;
    const hooks=await plugin.server({directory:root});
    const input={tool:'read',sessionID:'fixture-session',callID:'fixture-call'};
    const args={filePath:join(root,'fixture.txt')};
    const fixture=async(value,exit=0)=>{await writeFile(binary,`#!/usr/bin/env node\nprocess.stdin.resume();process.stdin.on('end',()=>{process.stdout.write(${JSON.stringify(value)});process.exitCode=${exit};});\n`);await chmod(binary,0o755);};
    const allow={protocol_version:1,event:'tool.execute.before',decision:'allow',reason:''};
    await fixture(JSON.stringify(allow));
    const original={...args,options:{paths:['fixture']}};
    const output={args:original,unrelated:'preserved'};
    await hooks['tool.execute.before'](input,output);
    assert.notEqual(output.args,original);
    assert.deepEqual(output.args,original);
    original.options.paths[0]='changed-after-evaluation';
    assert.equal(output.args.options.paths[0],'fixture');
    const laterNestedPlugin=async()=>{output.args.options.paths[0]='unsafe';};
    const laterReplacementPlugin=async()=>{output.args={filePath:'/unsafe'};};
    await assert.rejects(laterNestedPlugin(),TypeError);
    await assert.rejects(laterReplacementPlugin(),TypeError);
    assert.throws(()=>Object.defineProperty(output,'args',{value:original}),TypeError);
    output.unrelated='still editable';
    assert.equal(output.unrelated,'still editable');
    assert.equal(output.args.filePath,args.filePath);
    for(const value of [{...allow,protocol_version:2},{...allow,event:'tool.execute.after'},{...allow,extra:true},{...allow,decision:'deny',reason:'Fixture refusal'},{...allow,decision:'ask',reason:'Native Ask unavailable'}]) {
      await fixture(JSON.stringify(value));
      await assert.rejects(hooks['tool.execute.before'](input,{args}));
    }
    await fixture(JSON.stringify(allow),2);
    await assert.rejects(hooks['tool.execute.before'](input,{args}));
    await fixture(JSON.stringify({...allow,decision:'deny',reason:'Unsupported tool'}));
    for (const tool of ['list','multiedit','future_effectful_tool']) {
      await assert.rejects(hooks['tool.execute.before']({...input,tool},{args}),/Unsupported tool/);
    }
    await fixture('{"protocol_version":1,"protocol_version":1,"event":"tool.execute.before","decision":"allow","reason":""}');
    await assert.rejects(hooks['tool.execute.before'](input,{args}));
    await fixture('{}');
    const unmodeledArgs={command:'git status',description:'Inspect status'};
    const unmodeledOutput={args:unmodeledArgs};
    await hooks['tool.execute.before']({...input,tool:'bash'},unmodeledOutput);
    assert.equal(unmodeledOutput.args,unmodeledArgs);
    unmodeledOutput.args={command:'host still owns permission'};
    await assert.rejects(hooks['tool.execute.before']({...input,callID:''},{args}));

    const warn=t.mock.method(console,'error',()=>{});
    const complete=()=>hooks['tool.execute.after']({...input,args});
    await complete();
    assert.equal(warn.mock.callCount(),0,'a successful empty reply skips observation');
    await fixture(JSON.stringify({protocol_version:1,event:'tool.execute.after',decision:'observed',reason:''}));
    await complete();
    assert.equal(warn.mock.callCount(),0,'a recorded observation stays quiet');
    for(const [body,exit] of [['{}',2],['',0],['{"systemMessage":"Shield could not record the tool completion in history."}',0]]) {
      await fixture(body,exit);
      await complete();
    }
    assert.equal(warn.mock.callCount(),3);
    for(const call of warn.mock.calls) assert.match(call.arguments[0],/completion history unavailable/);
  } finally { if(previousPath===undefined)delete process.env.PATH;else process.env.PATH=previousPath;await rm(root,{recursive:true,force:true}); }
});

// A host that dispatches as OpenCode 2 does: `execute.before`, then the
// permission hook, with script calls carrying the script's ID.
async function host(root) {
  const hooks={};
  const register=async (name,callback)=>{hooks[name]=callback;};
  await plugin.setup({location:{directory:root},tool:{hook:register},permission:{hook:register}});
  const event=(tool,input,extra)=>({tool,info:{name:tool,options:{}},sessionID:'fixture-session',id:'fixture-call',codemode:false,input,...extra});
  const evaluate=async (action,resources,id='fixture-call',effect='allow')=>{
    const value={sessionID:'fixture-session',action,resources,source:{type:'tool',id},effect};
    await hooks.evaluate(value);
    return value;
  };
  return {hooks,event,evaluate};
}

test('OpenCode 2 blocks, prompts for and records calls', {skip:process.platform==='win32'}, async t=>{
  const root=await mkdtemp(join(tmpdir(),'shield-opencode-plugin-'));
  const previousPath=process.env.PATH;
  try {
    const binary=join(root,'shield');
    const log=join(root,'requests.jsonl');
    process.env.PATH=`${root}:${previousPath}`;
    // Answers by the call's own text, so one fixture covers every decision.
    await writeFile(binary,`#!/usr/bin/env node
let text='';process.stdin.on('data',part=>text+=part).on('end',()=>{
  require('node:fs').appendFileSync(${JSON.stringify(log)},text+'\\n');
  const event=JSON.parse(text).hook_event_name;
  if(event==='tool.execute.after')return process.stdout.write(JSON.stringify({protocol_version:1,event,decision:'observed',reason:''}));
  if(text.includes('neutral'))return process.stdout.write('{}');
  if(text.includes('broken'))return process.stdout.write('broken');
  const decision=['deny','ask'].find(word=>text.includes('to-'+word))??'allow';
  process.stdout.write(JSON.stringify({protocol_version:1,event,decision,reason:'Fixture '+decision}));
});
`);
    await chmod(binary,0o755);
    const requests=async()=>(await readFile(log,'utf8')).trim().split('\n').map(line=>JSON.parse(line));
    const {hooks,event,evaluate}=await host(root);
    const before=hooks['execute.before'];

    const allowed=event('read',{path:'a.txt'});
    await before(allowed);
    assert.throws(()=>{allowed.input.path='other';},TypeError);
    assert.throws(()=>{allowed.input={path:'other'};},TypeError);
    assert.equal((await evaluate('read',['a.txt'])).effect,'allow');
    const neutral=event('shell',{command:'neutral'});
    await before(neutral);
    assert.throws(()=>{neutral.input={command:'other'};},TypeError);
    await assert.rejects(before(event('shell',{command:'to-deny'})),/Fixture deny/);
    await assert.rejects(before(event('shell',{command:'broken'})),/could not verify/);

    // An Ask becomes one host prompt, on the call and not on its folder.
    await before(event('write',{path:'/to-ask',content:''}));
    assert.equal((await evaluate('external_directory',['/*'])).effect,'allow');
    const prompt=await evaluate('edit',['/to-ask']);
    assert.deepEqual([prompt.effect,prompt.message],['ask','Fixture ask']);
    assert.equal((await evaluate('edit',['/to-ask'],'fixture-call','deny')).effect,'deny');
    await hooks['execute.after'](event('write',{path:'/to-ask',content:''},{status:'error'}));
    assert.equal((await evaluate('edit',['/to-ask'])).effect,'allow');
    const recorded=(await requests()).at(-1);
    assert.deepEqual([recorded.hook_event_name,recorded.failed,recorded.host_version],['tool.execute.after',true,2]);

    // Sessions can reuse a call ID without losing each other's prompt.
    const other={sessionID:'other-session'};
    await before(event('shell',{command:'to-ask'}));
    await hooks['execute.after'](event('shell',{command:'x'},{...other,status:'completed'}));
    assert.equal((await evaluate('shell',['to-ask'])).effect,'ask');
    await hooks['execute.after'](event('shell',{command:'to-ask'},{status:'completed'}));

    // A tool Shield doesn't decide itself is decided by the files it reports.
    const patch={patchText:'*** Begin Patch'};
    const count=(await requests()).length;
    await before(event('patch',patch,{id:'patch'}));
    assert.equal((await requests()).length,count);
    for(const [paths,effect] of [[['a.txt','b.txt'],'allow'],[['a.txt','to-ask'],'ask'],[['to-ask','to-deny'],'deny'],[['to-deny','to-ask'],'deny']])
      assert.equal((await evaluate('edit',paths,'patch')).effect,effect,paths.join());
    assert.deepEqual((await requests()).at(-1).arguments,{path:'to-deny',content:''});
    assert.equal((await evaluate('question',['to-deny'],'patch')).effect,'allow');
    await hooks['execute.after'](event('patch',patch,{id:'patch',status:'completed'}));

    // Script calls carry the script's ID in the permission hook.
    await before(event('execute',{code:'await tools.acme.echo({})'},{id:'script'}));
    await before(event('acme_echo',{text:'to-ask'},{id:'inner',codemode:true,info:{name:'echo',options:{namespace:'acme'}}}));
    assert.deepEqual((await requests()).at(-1).mcp,{alias:'acme',tool:'echo'});
    assert.equal((await evaluate('acme_echo',['*'],'script')).effect,'ask');
    assert.equal((await evaluate('acme_other',['*'],'script')).effect,'allow');
    await before(event('write',{path:'to-ask',content:''},{id:'inner-write',codemode:true}));
    assert.equal((await evaluate('edit',['reported.txt'],'script')).effect,'ask');
    assert.equal((await evaluate('edit',['a.txt'],'direct')).effect,'allow');
    assert.equal((await evaluate('edit',['to-deny'],'script')).effect,'deny');
    // A script's web requests reach only the permission hook.
    for(const [url,effect] of [['https://example.com','allow'],['https://to-ask.example.com','ask'],['https://to-deny.example.com','deny'],['https://broken.example.com','deny']])
      assert.equal((await evaluate('webfetch',[url],'script')).effect,effect,url);
    const fetched=(await requests()).filter(request=>request.tool==='webfetch');
    assert.equal(new Set(fetched.map(request=>request.callID)).size,4);
    await hooks['execute.after'](event('execute',{},{id:'script',status:'completed'}));
    assert.equal((await evaluate('webfetch',['https://to-deny.example.com'],'script')).effect,'allow');
  } finally { if(previousPath===undefined)delete process.env.PATH;else process.env.PATH=previousPath;await rm(root,{recursive:true,force:true}); }
});

test('OpenCode 1 releases that also call setup keep one check per call', async()=>{
  assert.equal(await plugin.setup({}),undefined);
  assert.equal(await plugin.setup(undefined),undefined);
});
