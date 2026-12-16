import assert from 'node:assert/strict';
import { execFileSync } from 'node:child_process';
import fs from 'node:fs';
import os from 'node:os';
import path from 'node:path';
import test from 'node:test';
import { finalizeNotarization, signArchive, smokeArchive } from './archive.mjs';
import { digest } from './signing.mjs';

const version = '1.2.3';
const target = 'aarch64-apple-darwin';
const commit = 'a'.repeat(40);
const fingerprint = 'B'.repeat(40);
const notarizationId = 'aaaaaaaa-bbbb-cccc-dddd-eeeeeeeeeeee';

async function fixture(t, product, binaryPath, additional = []) {
  const temp = fs.mkdtempSync(path.join(os.tmpdir(), 'release-archive-fixture-'));
  t.after(() => fs.rmSync(temp, { recursive: true, force: true }));
  const input = path.join(temp, 'macos-input');
  const output = path.join(temp, 'release-output');
  fs.mkdirSync(input);
  const name = `${product}-${version}-${target}`;
  const packagePath = path.join(temp, name);
  const binary = path.join(packagePath, binaryPath);
  fs.mkdirSync(path.dirname(binary), { recursive: true });
  fs.writeFileSync(binary, 'unsigned fixture', { mode: 0o755 });
  const manifest = { binary_sha256: await digest(binary), source_revision: commit };
  for (const file of additional) {
    fs.writeFileSync(path.join(packagePath, file), 'unsigned fixture', { mode: 0o755 });
    manifest.additional_binaries = { ...manifest.additional_binaries, [file]: await digest(path.join(packagePath, file)) };
  }
  fs.writeFileSync(path.join(packagePath, 'BUILD.json'), JSON.stringify(manifest));
  const archive = name + '.tar.gz';
  const original = path.join(input, archive);
  execFileSync('/usr/bin/tar', ['-czf', original, '-C', temp, name]);
  const candidate = { version, target, commit, archive, sha256: await digest(original), public_revision: 'c'.repeat(40) };
  fs.writeFileSync(path.join(input, 'candidate.json'), JSON.stringify(candidate));
  fs.writeFileSync(original + '.sha256', `${candidate.sha256}  ${archive}\n`);
  fs.writeFileSync(path.join(input, 'unsigned-extra'), 'this must never be uploaded');
  const artifact = path.join(output, archive);
  const receipt = path.join(output, 'candidate.json');
  const steps = [];
  const signer = {
    fingerprint,
    withKeychain: async callback => callback(executable => {
      steps.push('sign');
      fs.appendFileSync(executable, ' signed');
    }),
    notarize: folder => {
      steps.push('notarize');
      assert.equal(fs.readFileSync(path.join(folder, binaryPath), 'utf8'), 'unsigned fixture signed');
      return notarizationId;
    },
    submitNotarization: folder => {
      steps.push('submitNotarization');
      assert.equal(fs.readFileSync(path.join(folder, binaryPath), 'utf8'), 'unsigned fixture signed');
      return notarizationId;
    },
  };
  const run = (program, args, options) => {
    if (program === '/usr/bin/lipo') return 'arm64\n';
    if (args[0] === '--version') {
      if (product === 'testrun') assert.deepEqual(Object.keys(options.env).sort(), ['HOME', 'PATH']);
      steps.push('smoke final');
      return `${product} ${version}\n`;
    }
    if (args[0] === '--json') {
      steps.push('smoke catalog');
      assert.deepEqual(Object.keys(options.env).sort(), ['HOME', 'PATH', 'TESTRUN_DATA_ROOT']);
      assert.ok(fs.statSync(options.env.TESTRUN_DATA_ROOT).isDirectory());
      return '{"ok":true,"server":"canonic-testrun"}';
    }
    if (args.at(-1) === '--check') {
      steps.push('smoke catalog');
      return JSON.stringify({ ok: true, server: { name: product, version }, tools: ['status'] });
    }
    if (args.at(-1) === '--skills-only') {
      steps.push('smoke catalog');
      assert.equal(JSON.parse(options.input).method, 'initialize');
      return '{"id":1,"result":{"serverInfo":{"name":"shield"}}}\n';
    }
    assert.equal(program, '/usr/bin/tar');
    const portable = process.platform === 'darwin' ? args : args
      .filter((arg, index) => !['--no-mac-metadata', '--uid', '--gid'].includes(arg) && !['--uid', '--gid'].includes(args[index - 1]))
      .map(arg => arg === 'gnutar' ? 'gnu' : arg);
    return execFileSync(program, portable, { encoding: 'utf8' });
  };
  const verify = (executable, expected) => {
    steps.push('verify final');
    assert.equal(expected, fingerprint);
    assert.equal(fs.readFileSync(executable, 'utf8'), 'unsigned fixture signed');
  };
  const sign = (overrides = {}) => signArchive(input, output, product, version, target, commit, {
    platform: 'darwin', arch: 'arm64', run, verify,
    signing: async callback => {
      const result = await callback(signer);
      steps.push('cleanup');
      return result;
    },
    ...overrides,
  });
  const smoke = overrides => smokeArchive(output, product, version, target, commit,
    { platform: 'darwin', arch: 'arm64', fingerprint, run, ...overrides });
  return { archive, artifact, candidate, input, original, output, packagePath, receipt, run, sign, smoke, steps, temp };
}

test('archive signing updates binary, archive and candidate digests without changing layout or source', async t => {
  for (const [product, binary] of [['acme', 'acme'], ['testrun', 'bin/testrun'], ['shield', 'shield']]) {
    const f = await fixture(t, product, binary);
    await f.sign();
    assert.deepEqual(f.steps, ['sign', 'notarize', 'verify final', 'cleanup']);
    assert.equal(await digest(f.original), f.candidate.sha256);
    assert.deepEqual(fs.readdirSync(f.output).sort(), [f.archive, f.archive + '.sha256', 'candidate.json', 'macos-signing.json'].sort());
    await f.smoke(product === 'acme' ? { probe: 'catalog' } : {});
    assert.deepEqual(f.steps.slice(-2), ['smoke final', 'smoke catalog']);
    const sha256 = await digest(f.artifact);
    assert.notEqual(sha256, f.candidate.sha256);
    assert.deepEqual(JSON.parse(fs.readFileSync(f.receipt, 'utf8')), { ...f.candidate, sha256 });
    assert.deepEqual(JSON.parse(fs.readFileSync(path.join(f.output, 'macos-signing.json'), 'utf8')), { fingerprint, notarizationId, sha256 });
    assert.equal(fs.readFileSync(f.artifact + '.sha256', 'utf8'), `${sha256}  ${f.archive}\n`);
    const extracted = path.join(f.temp, 'final');
    fs.mkdirSync(extracted);
    execFileSync('/usr/bin/tar', ['-xzf', f.artifact, '-C', extracted]);
    const packaged = path.join(extracted, f.archive.slice(0, -7));
    const build = JSON.parse(fs.readFileSync(path.join(packaged, 'BUILD.json'), 'utf8'));
    assert.deepEqual(build, { source_revision: commit, binary_sha256: await digest(path.join(packaged, binary)) });
    assert.equal(fs.statSync(path.join(packaged, binary)).mode & 0o777, 0o755);
    assert.equal(fs.statSync(path.join(packaged, binary)).mtimeMs, 0);
  }
});

test('signs, verifies and records every executable the build recorded', async t => {
  const f = await fixture(t, 'acme', 'acme', ['acme-helper']);
  await f.sign();
  assert.deepEqual(f.steps, ['sign', 'sign', 'notarize', 'verify final', 'verify final', 'cleanup']);
  const extracted = path.join(f.temp, 'final');
  fs.mkdirSync(extracted);
  execFileSync('/usr/bin/tar', ['-xzf', f.artifact, '-C', extracted]);
  const packaged = path.join(extracted, f.archive.slice(0, -7));
  const signed = await digest(path.join(packaged, 'acme-helper'));
  assert.equal(fs.readFileSync(path.join(packaged, 'acme-helper'), 'utf8'), 'unsigned fixture signed');
  assert.deepEqual(JSON.parse(fs.readFileSync(path.join(packaged, 'BUILD.json'), 'utf8')), {
    source_revision: commit, binary_sha256: await digest(path.join(packaged, 'acme')), additional_binaries: { 'acme-helper': signed },
  });
});

test('refuses an additional executable that is outside the package or differs from its record', async t => {
  for (const [recorded, expected] of [
    [{ '../evil': 'a'.repeat(64) }, /invalid additional executable/],
    [{ acme: 'a'.repeat(64) }, /invalid additional executable/],
    [{ 'acme-helper': 'a'.repeat(64) }, /acme-helper does not match its build record/],
  ]) {
    const f = await fixture(t, 'acme', 'acme', ['acme-helper']);
    const manifest = JSON.parse(fs.readFileSync(path.join(f.packagePath, 'BUILD.json'), 'utf8'));
    fs.writeFileSync(path.join(f.packagePath, 'BUILD.json'), JSON.stringify({ ...manifest, additional_binaries: recorded }));
    execFileSync('/usr/bin/tar', ['-czf', f.original, '-C', f.temp, path.basename(f.packagePath)]);
    const sha256 = await digest(f.original);
    fs.writeFileSync(path.join(f.input, 'candidate.json'), JSON.stringify({ ...f.candidate, sha256 }));
    fs.writeFileSync(f.original + '.sha256', `${sha256}  ${f.archive}\n`);
    await assert.rejects(f.sign(), expected);
    assert.deepEqual(f.steps, []);
    assert.equal(fs.existsSync(f.output), false);
  }
});

test('failure to verify packed bytes leaves the original candidate and no signing evidence', async t => {
  const f = await fixture(t, 'acme', 'acme');
  await assert.rejects(f.sign({ verify() { throw new Error('fixture signature mismatch'); } }), /signature mismatch/);
  assert.equal(await digest(f.original), f.candidate.sha256);
  assert.equal(fs.existsSync(f.output), false);
  fs.appendFileSync(f.original, 'changed bytes');
  await assert.rejects(f.sign(), /does not match the release input/);
  assert.deepEqual(f.steps, ['sign', 'notarize']);
});

test('async signing submits without waiting and finalizeNotarization finalizes macos-signing.json off-macOS', async t => {
  const f = await fixture(t, 'hub', 'hub');
  await f.sign({ waitForAcceptance: false });
  assert.deepEqual(f.steps, ['sign', 'submitNotarization', 'verify final', 'cleanup']);
  const submitted = JSON.parse(fs.readFileSync(path.join(f.output, 'macos-signing.json'), 'utf8'));
  assert.equal(submitted.status, 'Submitted');
  assert.equal(submitted.notarizationId, notarizationId);
  await f.smoke();

  const waited = [];
  await finalizeNotarization([f.output], 'hub', version, commit, {
    fingerprint,
    wait: async ids => { waited.push(...ids); },
  });
  assert.deepEqual(waited, [notarizationId]);
  const finalized = JSON.parse(fs.readFileSync(path.join(f.output, 'macos-signing.json'), 'utf8'));
  assert.deepEqual(finalized, { fingerprint, notarizationId, sha256: submitted.sha256 });
});

test('the credential-free smoke step rejects outputs changed by the executable', async t => {
  const f = await fixture(t, 'acme', 'acme');
  await f.sign();
  const signed = fs.readFileSync(f.artifact);
  await assert.rejects(f.smoke({ run(program, args, options) {
    if (args[0] === '--version') fs.appendFileSync(f.artifact, 'changed during smoke');
    return f.run(program, args, options);
  } }), /changed during the smoke check/);
  fs.writeFileSync(f.artifact, signed);
  fs.writeFileSync(path.join(f.output, 'surplus'), 'unexpected output');
  await assert.rejects(f.smoke(), /Unexpected files in the signed release output/);
});
