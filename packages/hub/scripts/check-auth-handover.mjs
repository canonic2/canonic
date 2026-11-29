import { buildReleases, cargoExecutable, fixtureTest } from './check-handover-releases.mjs';
import { spawn, spawnSync } from 'node:child_process';
import path from 'node:path';
import { fileURLToPath } from 'node:url';

const hub=path.resolve(path.dirname(fileURLToPath(import.meta.url)),'..');
const flags=process.argv.slice(2);
let focused;
const filterIndex=flags.indexOf('--filter');
if(filterIndex!==-1){
  focused=flags[filterIndex+1];
  flags.splice(filterIndex,2);
  if(typeof focused!=='string' || focused.length>180 || !/^auth_handover_independent_releases_[a-z_]+$/.test(focused))throw new Error('Expected a named auth handover fixture');
}
if(flags.length>2 || new Set(flags).size!==flags.length || flags.some((flag)=>!['--reuse','--store'].includes(flag)))throw new Error('Expected --reuse and/or --store');
if(focused && flags.includes('--store'))throw new Error('--filter cannot select native-store fixtures');
const binaries=flags.includes('--reuse')
  ? ['source','successor-0','successor-1'].map((name)=>path.join(hub,'target/auth-handover-releases/binaries',`${name}${process.platform==='win32'?'.exe':''}`))
  : await buildReleases('auth-handover-releases');
if(flags.includes('--store') && process.platform==='darwin'){
  // SIGN_IDENTITY selects a certificate fingerprint; otherwise the first Apple
  // Development identity in the login keychain keeps grants stable.
  const listed=spawnSync('/usr/bin/security',['find-identity','-v','-p','codesigning'],{encoding:'utf8',timeout:30_000});
  const identity=process.env.SIGN_IDENTITY
    || listed.stdout?.split('\n').find((line)=>line.includes('Apple Development'))?.trim().split(/\s+/)[1];
  if(!identity || !/^[0-9a-f]{40}$/i.test(identity))throw new Error('Native Keychain handover needs a stable SIGN_IDENTITY certificate fingerprint or an Apple Development identity');
  for(const binary of binaries){
    const result=spawnSync('/usr/bin/codesign',['--force','--sign',identity,'--identifier','dev.canonic.hub.auth-handover-fixture',binary],{stdio:'inherit',timeout:30_000});
    if(result.error)throw result.error;
    if(result.status!==0)throw new Error('Native Keychain fixture signing failed');
  }
}
const filter=focused ?? (flags.includes('--store')?'auth_handover_native_store_independent_releases':'auth_handover_independent_releases');
const child=spawn(cargoExecutable(),fixtureTest(filter),{
  cwd:hub,stdio:'inherit',env:{...process.env,HUB_TEST_AUTH_BINARIES:JSON.stringify(binaries)},
});
const code=await new Promise((resolve,reject)=>{child.once('error',reject);child.once('exit',resolve);});
if(code!==0)throw new Error(`Auth handover fixtures failed: ${code}`);
