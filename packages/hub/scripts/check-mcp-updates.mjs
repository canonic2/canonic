// Owns copied source, three independently compiled identities and native fixtures.
import { buildReleases, fixtureTest } from './check-handover-releases.mjs';
import { spawn } from 'node:child_process';
import path from 'node:path';
import { fileURLToPath } from 'node:url';

const hub=path.resolve(path.dirname(fileURLToPath(import.meta.url)),'..');
const flags=process.argv.slice(2);
const sources = new Map([
  ['--state-upgrade-from-17', 17],
  ['--state-upgrade', 18],
  ['--state-upgrade-from-19', 19],
  ['--state-upgrade-from-20', 20],
]);
if (flags.length > 1 || flags.some((flag) => flag !== '--reuse' && !sources.has(flag))) {
  throw new Error('Expected no arguments, --reuse, --state-upgrade, --state-upgrade-from-17, --state-upgrade-from-19 or --state-upgrade-from-20');
}
const sourceState = sources.get(flags[0]);
const stateUpgrade = sourceState !== undefined;
if(stateUpgrade && process.platform!=='darwin')throw new Error('Live project-manager handover requires macOS');
// --reuse is only for fixture-only edits after a successful native build; code,
// dependency or resident-contract changes require the default fresh builds.
const binaries=flags.includes('--reuse')
  ? ['source','successor-0','successor-1'].map((name)=>path.join(hub,'target/mcp-update-releases/binaries',`${name}${process.platform==='win32'?'.exe':''}`))
  : await buildReleases(stateUpgrade ? `state-upgrade-from-${sourceState}` : 'mcp-update-releases', {sourceState});
const child=spawn('cargo',fixtureTest(stateUpgrade?'mcp_state_upgrade_':'mcp_updates_independent_releases'),{
  cwd:hub,stdio:'inherit',env:{...process.env,HUB_TEST_MCP_BINARIES:JSON.stringify(binaries),
    ...(stateUpgrade ? {HUB_TEST_MCP_SOURCE_STATE: String(sourceState)} : {})},
});
const code=await new Promise((resolve,reject)=>{child.once('error',reject);child.once('exit',resolve);});
if(code!==0)throw new Error(`MCP update fixtures failed: ${code}`);
