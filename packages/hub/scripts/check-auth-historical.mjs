// The caller builds the selected historical source unchanged in debug mode so
// that its own fixture-home override is active. Never pass an installed release.
import { realpath } from 'node:fs/promises';
import { spawn, spawnSync } from 'node:child_process';
import path from 'node:path';
import { fileURLToPath } from 'node:url';
import { cargoExecutable, fixtureTest } from './check-handover-releases.mjs';

const hub=path.resolve(path.dirname(fileURLToPath(import.meta.url)),'..');

const selected=process.argv[2];
if(process.argv.length!==3 || !selected || !path.isAbsolute(selected))throw new Error('Pass the absolute path of the isolated historical debug executable');
const binary=await realpath(selected);
if(path.basename(path.dirname(binary))!=='debug')throw new Error('Historical acceptance requires the source debug build');
const version=spawnSync(binary,['--version'],{encoding:'utf8',timeout:10_000});
if(version.status!==0 || version.stdout.trim()!=='hub 0.37.0')throw new Error('Expected unmodified historical Hub 0.37.0');
const child=spawn(cargoExecutable(),fixtureTest('auth_handover_historical_reader'),{
  cwd:hub,stdio:'inherit',env:{...process.env,HUB_TEST_AUTH_HISTORICAL:binary},
});
const code=await new Promise((resolve,reject)=>{child.once('error',reject);child.once('exit',resolve);});
if(code!==0)throw new Error(`Historical reader fixture failed: ${code}`);
