// Build distinct release identities from maintained source in an owned cache,
// then exercise actual installed-image replacement in a disposable fixture.
import { chmod, cp, copyFile, mkdir, readdir, readFile, rm, writeFile } from 'node:fs/promises';
import { spawn, spawnSync } from 'node:child_process';
import path from 'node:path';
import { fileURLToPath } from 'node:url';

const hub = path.resolve(path.dirname(fileURLToPath(import.meta.url)), '..');
const repository = path.resolve(hub, '../..');

/** Arguments for one named ignored integration fixture, run alone. */
export function fixtureTest(filter) {
  return ['nextest', 'run', '--locked', '--test', 'integration', '--run-ignored', 'only', '--test-threads', '1', filter];
}

async function cargo(directory, args, env = {}) {
  if (process.platform === 'win32' && !process.env.SystemRoot) throw new Error('Windows fixture requires SystemRoot');
  console.log(`cargo ${args.join(' ')} (in ${directory})`);
  const child = spawn('cargo', args, {
    cwd: directory, stdio: 'inherit', detached: true, env: { ...process.env, ...env },
  });
  const timeout = setTimeout(() => {
    if (child.exitCode !== null || child.signalCode !== null) return;
    if (process.platform === 'win32') {
      spawnSync(path.join(process.env.SystemRoot, 'System32', 'taskkill.exe'),
        ['/PID', String(child.pid), '/T', '/F'], { stdio: 'inherit', timeout: 10_000 });
    } else process.kill(-child.pid, 'SIGTERM');
  }, 600_000);
  try {
    await new Promise((resolve, reject) => {
      child.once('error', reject);
      child.once('exit', (code, signal) => code === 0 ? resolve() : reject(new Error(`cargo failed: ${code ?? signal}`)));
    });
  } finally { clearTimeout(timeout); }
}

export async function buildReleases(purpose = 'handover-releases', { sourceState } = {}) {
const stateUpgrade = sourceState !== undefined;
if (stateUpgrade && ![17, 18, 19, 20].includes(sourceState)) throw new Error('Unsupported source state fixture');
if (!/^[a-z][a-z0-9-]{0,48}$/.test(purpose)) throw new Error('Invalid fixture cache name');
const cache = path.join(hub, 'target', purpose);
const source = path.join(cache, 'source');
const artifacts = path.join(cache, 'binaries');
await mkdir(artifacts, { recursive: true });

for (const name of ['hub', 'cli-update', 'agent-kit', 'connection-kit', 'supervisor-kit', 'mcp-kit', 'tui-kit']) {
  const original = path.join(repository, 'packages', name);
  const destination = path.join(source, 'packages', name);
  await mkdir(destination, { recursive: true });
  // This directory belongs only to this builder. Recreate copied sources so
  // removed modules/docs cannot survive from a prior run; retain Cargo caches.
  for (const entry of await readdir(destination)) {
    if (entry !== 'target') await rm(path.join(destination, entry), { recursive: true, force: true });
  }
  for (const entry of await readdir(original)) {
    if (['target', 'node_modules', '.git', 'labs', '.hub'].includes(entry)) continue;
    await cp(path.join(original, entry), path.join(destination, entry), {
      recursive: true,
      filter: (item) => !['target', 'node_modules', '.git', 'labs', '.hub'].includes(path.basename(item)),
    });
  }
}
await copyFile(path.join(repository, 'LICENSE'), path.join(source, 'LICENSE'));
const packageRoot = path.join(source, 'packages/hub');
const crateRoot = path.join(packageRoot, 'crates/hub');
const manifestPath = path.join(crateRoot, 'Cargo.toml');
const lockPath = path.join(packageRoot, 'Cargo.lock');
const manifest = await readFile(manifestPath, 'utf8');
const lock = await readFile(lockPath, 'utf8');
const match = manifest.match(/^version = "(\d+)\.(\d+)\.(\d+)"$/m);
if (!match) throw new Error('acceptance builder needs a stable semantic Hub package version');
const versions = (stateUpgrade ? [0, 1] : [0, 1, 2])
  .map((step) => `${match[1]}.${match[2]}.${Number(match[3]) + step}`);
const stateStorage = path.join(crateRoot, 'src/workspaces/storage.rs');
const storage = stateUpgrade ? await readFile(stateStorage, 'utf8') : null;
const stateVersion = storage?.match(/const STATE_VERSION: u32 = (\d+);/);
if (stateUpgrade && (!stateVersion || Number(stateVersion[1]) <= sourceState)) {
  throw new Error('State handover fixture requires a successor with a newer format');
}
const binaries = [];
for (const [index, version] of versions.entries()) {
  await writeFile(manifestPath, manifest.replace(match[0], `version = "${version}"`));
  const packageEntry = `name = "canonic-hub"\nversion = "${match[1]}.${match[2]}.${match[3]}"`;
  if (!lock.includes(packageEntry)) throw new Error('Hub lock entry does not match the package version');
  await writeFile(lockPath, lock.replace(packageEntry, `name = "canonic-hub"\nversion = "${version}"`));
  if (stateUpgrade) {
    await writeFile(stateStorage, index === 0 ? storage.replace(stateVersion[0], `const STATE_VERSION: u32 = ${sourceState};`) : storage);
    if (index === 1) {
      await writeFile(path.join(packageRoot, 'docs', 'upgrade-fixture.md'), '# Successor documentation\n');
    }
  }
  await cargo(packageRoot, ['build', '--locked']);
  const target=process.env.CARGO_TARGET_DIR || path.join(packageRoot,'target');
  if(!path.isAbsolute(target))throw new Error('Fixture CARGO_TARGET_DIR must be absolute');
  const image=path.join(artifacts, `${index === 0 ? 'source' : `successor-${index - 1}`}${process.platform === 'win32' ? '.exe' : ''}`);
  await copyFile(path.join(target, `debug/hub${process.platform === 'win32' ? '.exe' : ''}`), image);
  // Cargo inherits the host umask. Fixture images must meet the same ownership
  // checks as an installation even on a group-writable development checkout.
  if(process.platform!=='win32')await chmod(image,0o700);
  binaries.push(image);
}
return binaries;
}

if (path.resolve(process.argv[1] ?? '') === fileURLToPath(import.meta.url)) {
if (process.platform !== 'darwin') throw new Error('Hub native handover acceptance requires macOS');
const binaries = await buildReleases();
await cargo(hub, fixtureTest('handover_independent_releases'),
  { HUB_TEST_HANDOVER_BINARIES: JSON.stringify(binaries) });
}
