// CI writes a receipt only after release-build (including extracted startup) succeeds.
// Recompute the complete file inventory both at collection and before promotion.
import assert from 'node:assert/strict';
import { execFileSync } from 'node:child_process';
import { createHash } from 'node:crypto';
import fs from 'node:fs';
import os from 'node:os';
import path from 'node:path';
import { pathToFileURL } from 'node:url';

export const targets = ['x86_64', 'aarch64'].flatMap(arch =>
  ['unknown-linux-gnu', 'pc-windows-msvc', 'apple-darwin'].map(platform => arch + '-' + platform));

const read = file => JSON.parse(fs.readFileSync(file, 'utf8'));
const hash = bytes => createHash('sha256').update(bytes).digest('hex');
const write = (file, value) => fs.writeFileSync(file, JSON.stringify(value, null, 2) + '\n');
const output = (name, value) => fs.appendFileSync(process.env.GITHUB_OUTPUT, name + '=' + value + '\n');

export function identity(commit, version, git = execFileSync) {
  assert.match(commit, /^[0-9a-f]{40}$/);
  assert.match(version, /^\d+\.\d+\.\d+$/);
  // Git object IDs are independent of checkout paths and Windows line endings.
  // Promotion may run newer orchestration on main; the archived build's
  // identity always belongs to the exact source commit that Full CI tested.
  const revision = (...paths) => hash(git('git', ['ls-tree', '-r', commit, '--', ...paths]));
  return {
    schema: 1, product: 'testrun', version, commit,
    builder: revision('packages/testrun/xtask', 'packages/testrun/rust-toolchain.toml',
      'packages/testrun/.cargo', 'packages/testrun/crates/testrun/build.rs',
      'tools/docker/linux-release', '.github/actions/setup-rust-macos', '.github/scripts/testrun-macos.sh', '.github/scripts/testrun-qualification.mjs',
      '.github/workflows/ci-testrun.yml'),
    tooling: revision('release', 'tools/release', '.github/scripts', '.github/actions',
      ...['ci-testrun', 'ci-rust', 'ci-windows', 'ci-agent-kit-consumers', 'ci-release-scripts',
        'cd-testrun', 'cd-preflight', 'cd-cli-release'].map(name => '.github/workflows/' + name + '.yml')),
  };
}

export function inventory(dir, { commit, version }, target) {
  assert.ok(targets.includes(target));
  const archive = 'testrun-' + version + '-' + target + (target.endsWith('msvc') ? '.zip' : '.tar.gz');
  const names = [archive, archive + '.sha256', 'candidate.json'];
  if (target.endsWith('linux-gnu')) names.push(archive + '.linux.json');
  assert.deepEqual(fs.readdirSync(dir).sort(), names.sort());
  const files = {};
  for (const name of names) {
    const file = path.join(dir, name);
    assert.ok(fs.lstatSync(file).isFile());
    files[name] = hash(fs.readFileSync(file));
  }
  assert.deepEqual(read(path.join(dir, 'candidate.json')),
    { version, target, commit, archive, sha256: files[archive] });
  assert.equal(fs.readFileSync(path.join(dir, archive + '.sha256'), 'utf8'), files[archive] + '  ' + archive + '\n');
  return files;
}

export function validateRun(run, id, commit, resume) {
  assert.match(id, /^[1-9]\d*$/);
  assert.equal(String(run.id), id);
  assert.equal(run.head_repository.full_name, 'canonic2/canonic');
  assert.equal(run.path.split('@')[0], '.github/workflows/ci-testrun.yml');
  assert.equal(run.event, 'workflow_dispatch');
  assert.equal(run.head_branch, 'main');
  assert.equal(run.head_sha, commit);
  assert.equal(run.status, 'completed');
  assert.ok(run.conclusion === 'success' || (resume && run.conclusion === 'failure'));
}

export function verify(dir, expected, target) {
  const receipt = read(path.join(dir, 'receipt.json'));
  assert.deepEqual(receipt.identity, expected);
  assert.equal(receipt.target, target);
  assert.deepEqual(receipt.files, inventory(path.join(dir, 'output'), expected, target));
  assert.ok(receipt.environment.rust.split(/\r?\n/).includes('host: ' + target));
  assert.match(receipt.run, /^[1-9]\d*$/);
  return receipt;
}

export function manifest(root, expected, run) {
  const archives = {};
  for (const target of targets) {
    archives[target] = verify(path.join(root, 'qualified-' + target), expected, target);
  }
  return { run, identity: expected, archives };
}

function main(mode) {
  const { RELEASE_COMMIT: commit, RELEASE_TARGET: target, RELEASE_VERSION: version,
    GITHUB_RUN_ID: run, CI_RUN: ci } = process.env;
  if (mode === 'version') {
    const toml = fs.readFileSync('packages/testrun/Cargo.toml', 'utf8');
    const value = toml.split('[workspace.package]')[1].split('[')[0].match(/^version\s*=\s*"([\d.]+)"/m)[1];
    identity(commit, value);
    output('version', value);
    return;
  }
  const expected = identity(commit, version);
  if (mode !== 'promote') {
    assert.equal(execFileSync('git', ['rev-parse', 'HEAD'], { encoding: 'utf8' }).trim(), commit);
  }
  if (mode === 'record') {
    const tool = (program, ...args) => execFileSync(program, args,
      { cwd: 'packages/testrun', encoding: 'utf8' }).trim();
    const environment = {
      os: os.version(), release: os.release(), image: process.env.ImageVersion,
      rust: tool('rustc', '-vV'), java: tool('javac', '-version'),
      android: 'android-36 / 36.0.0', msvc: process.env.VCToolsVersion,
    };
    if (process.platform === 'darwin') {
      environment.xcode = tool('xcodebuild', '-version');
      environment.sdk = tool('xcrun', '--sdk', 'macosx', '--show-sdk-version');
      environment.libclang = hash(fs.readFileSync(path.join(process.env.LIBCLANG_PATH, 'libclang.dylib')));
    }
    write('bundle/receipt.json', { identity: expected, run, target, environment,
      files: inventory('bundle/output', expected, target) });
  } else if (mode === 'reuse') {
    try {
      verify('previous', expected, target);
    } catch (error) {
      console.warn('Rebuilding ' + target + ': ' + error.message);
      return;
    }
    fs.renameSync('previous', 'bundle');
    output('reused', 'true');
  } else if (mode === 'collect') {
    write('qualification.json', manifest('inputs', expected, run));
  } else if (mode === 'promote') {
    assert.deepEqual(manifest('inputs', expected, ci), read('qualification.json'));
  } else if (mode === 'resume') {
    validateRun(read('run.json'), ci, commit, true);
  } else {
    throw new Error('Unknown qualification step ' + mode);
  }
}

if (process.argv[1] && import.meta.url === pathToFileURL(process.argv[1]).href) main(process.argv[2]);
