import assert from 'node:assert/strict';
import fs from 'node:fs';
import os from 'node:os';
import path from 'node:path';
import test from 'node:test';

import { digest } from '../../tools/release/candidate.mjs';
import { signWindowsArchive, smokeWindowsArchive } from './archive.mjs';
import { extractZip, writeZip } from './zip.mjs';

const VERSION = '1.2.3';
const COMMIT = 'a'.repeat(40);
const PUBLISHER = '1.3.6.1.4.1.311.97.990309390.766961637.194916062.941502583';
const X64 = 'x86_64-pc-windows-msvc';
const ARM64 = 'aarch64-pc-windows-msvc';

/** A minimal executable header for `machine`. */
function executable(machine) {
  const bytes = Buffer.alloc(0x50);
  bytes.write('MZ', 'latin1');
  bytes.writeUInt32LE(0x40, 0x3c);
  bytes.write('PE\0\0', 0x40, 'latin1');
  bytes.writeUInt16LE(machine, 0x44);
  return bytes;
}

async function fixture(t, { product = 'acme', target = X64, binary = `${product}.exe`, additional = [], machine, extra = {}, recorded, flat = false } = {}) {
  const root = fs.mkdtempSync(path.join(os.tmpdir(), 'windows-archive-fixture-'));
  t.after(() => fs.rmSync(root, { recursive: true, force: true }));
  const name = `${product}-${VERSION}-${target}`;
  const stage = path.join(root, name);
  const content = executable(machine ?? (target === X64 ? 0x8664 : 0xaa64));
  const add = (file, bytes) => {
    fs.mkdirSync(path.dirname(path.join(stage, file)), { recursive: true });
    fs.writeFileSync(path.join(stage, file), bytes);
  };
  for (const file of [binary, ...additional]) add(file, content);
  for (const [file, bytes] of Object.entries(extra)) add(file, bytes);
  add('licenses/acme/LICENSE', 'Acme');
  const manifest = { source_revision: COMMIT, binary_sha256: await digest(path.join(stage, binary)) };
  for (const file of additional) {
    manifest.additional_binaries = { ...manifest.additional_binaries, [file]: await digest(path.join(stage, file)) };
  }
  add('BUILD.json', JSON.stringify({ ...manifest, ...recorded }));
  const input = path.join(root, 'input');
  fs.mkdirSync(input);
  const archive = `${name}.zip`;
  writeZip(stage, flat ? '' : name, path.join(input, archive));
  const candidate = { version: VERSION, target, commit: COMMIT, archive, sha256: await digest(path.join(input, archive)), public_revision: 'c'.repeat(40) };
  fs.writeFileSync(path.join(input, 'candidate.json'), JSON.stringify(candidate));
  fs.writeFileSync(path.join(input, `${archive}.sha256`), `${candidate.sha256}  ${archive}\n`);
  const output = path.join(root, 'output');
  const signed = [];
  const verified = [];
  const release = { product, version: VERSION, target, commit: COMMIT };
  const sign = overrides => signWindowsArchive(input, output, release, {
    async sign(files) {
      for (const file of files) {
        signed.push(path.basename(file));
        fs.appendFileSync(file, 'signature');
      }
      return { publisherId: PUBLISHER };
    },
    verify(file, publisher) {
      assert.equal(publisher, PUBLISHER);
      assert.ok(fs.readFileSync(file, 'latin1').endsWith('signature'));
      verified.push(path.basename(file));
    },
    ...overrides,
  });
  return { root, name, archive, binary, candidate, input, output, release, sign, signed, verified };
}

test('signing replaces the executables and every digest that covers them', async t => {
  for (const options of [
    {}, { target: ARM64, additional: ['acme-helper.exe'] }, { product: 'testrun', binary: 'bin/testrun.exe' },
    { product: 'shield', flat: true }, { product: 'shield', flat: true, target: ARM64 },
  ]) {
    const f = await fixture(t, options);
    await f.sign();
    const expected = [path.basename(f.binary), ...options.additional ?? []];
    assert.deepEqual([f.signed, f.verified], [expected, expected]);
    assert.deepEqual(fs.readdirSync(f.output).sort(), [f.archive, `${f.archive}.sha256`, 'candidate.json', 'windows-signing.json'].sort());
    const sha256 = await digest(path.join(f.output, f.archive));
    const read = file => JSON.parse(fs.readFileSync(path.join(f.output, file), 'utf8'));
    assert.notEqual(sha256, f.candidate.sha256);
    assert.deepEqual(read('candidate.json'), { ...f.candidate, sha256 });
    assert.deepEqual(read('windows-signing.json'), { publisherId: PUBLISHER, sha256 });
    assert.equal(fs.readFileSync(path.join(f.output, `${f.archive}.sha256`), 'utf8'), `${sha256}  ${f.archive}\n`);

    const final = path.join(f.root, 'final');
    extractZip(path.join(f.output, f.archive), final);
    const folder = options.flat ? final : path.join(final, f.name);
    const build = JSON.parse(fs.readFileSync(path.join(folder, 'BUILD.json'), 'utf8'));
    assert.equal(build.binary_sha256, await digest(path.join(folder, f.binary)));
    for (const file of options.additional ?? []) assert.equal(build.additional_binaries[file], await digest(path.join(folder, file)));
    assert.equal(fs.readFileSync(path.join(folder, 'licenses/acme/LICENSE'), 'utf8'), 'Acme');
    assert.equal(await digest(path.join(f.input, f.archive)), f.candidate.sha256);
  }
});

test('unexpected executables are refused before anything is signed', async t => {
  for (const [options, expected] of [
    [{ flat: true }, /Expected one acme-/],
    [{ product: 'shield', flat: true, extra: { 'other.exe': executable(0x8664) } }, /does not name the executable other\.exe/],
    [{ machine: 0xaa64 }, /acme\.exe does not match its build record or architecture/],
    [{ recorded: { binary_sha256: '0'.repeat(64) } }, /does not match its build record/],
    [{ recorded: { additional_binaries: { '../evil.exe': '0'.repeat(64) } } }, /invalid additional executable/],
    [{ extra: { 'lib/helper.dll': executable(0x8664) } }, /does not name the executable lib\/helper\.dll/],
  ]) {
    const f = await fixture(t, options);
    await assert.rejects(f.sign(), expected);
    assert.deepEqual(f.signed, []);
    assert.equal(fs.existsSync(f.output), false);
  }
});

test('the smoke test runs only the recorded, signed executable of the trusted profile', async t => {
  const f = await fixture(t, { target: ARM64, additional: ['acme-helper.exe'] });
  const checks = [];
  const smoke = overrides => smokeWindowsArchive(f.output, f.release, {
    publisherId: PUBLISHER,
    verify: file => checks.push(`verify ${path.basename(file)}`),
    report: file => { checks.push(`run ${path.basename(file)}`); return `acme ${VERSION}`; },
    ...overrides,
  });
  await f.sign();
  await smoke();
  assert.deepEqual(checks, ['verify acme.exe', 'verify acme-helper.exe', 'run acme.exe']);
  const report = () => assert.fail('must not run');
  await assert.rejects(smoke({ publisherId: '', report }), /PUBLISHER_ID/);
  await assert.rejects(smoke({ publisherId: `${PUBLISHER}1`, report }), /signing record does not match/);
  await assert.rejects(smoke({ verify() { throw new Error('fixture mismatch'); }, report }), /fixture mismatch/);
  await assert.rejects(smoke({ report: () => 'acme 9.9.9' }), /reports "acme 9\.9\.9", not 1\.2\.3/);
});

test('a failed signature or check leaves no signed output behind', async t => {
  const f = await fixture(t);
  await assert.rejects(f.sign({ verify() { throw new Error('fixture mismatch'); } }), /fixture mismatch/);
  await assert.rejects(f.sign({ async sign() { throw new Error('fixture refusal'); } }), /fixture refusal/);
  assert.deepEqual(fs.readdirSync(f.root).sort(), [f.name, 'input'].sort());
  fs.appendFileSync(path.join(f.input, f.archive), 'changed');
  await assert.rejects(f.sign(), /does not match its candidate record/);
});

test('extraction refuses members outside the destination, damage and excess size', async t => {
  const f = await fixture(t);
  const source = path.join(f.input, f.archive);
  assert.throws(() => extractZip(source, path.join(f.root, 'limited'), { entries: 100, bytes: 10 }), /extraction limits/);
  const original = fs.readFileSync(source);
  // Same-length names keep the archive's offsets valid.
  for (const name of ['../evil.exe', 'a/../x/y.exe', 'C:evil/x.exe', 'a\\evil/x.ex']) {
    const bytes = Buffer.from(original.toString('latin1').replaceAll(`${f.name}/acme.exe`,
      name.padEnd(`${f.name}/acme.exe`.length, 'x')), 'latin1');
    const file = path.join(f.root, 'changed.zip');
    fs.writeFileSync(file, bytes);
    const out = path.join(f.root, 'out');
    assert.throws(() => extractZip(file, out), /Invalid or duplicate archive member/);
    fs.rmSync(out, { recursive: true, force: true });
  }
  const damaged = Buffer.from(original);
  const directory = damaged.lastIndexOf('PK\x01\x02', undefined, 'latin1');
  damaged.writeUInt32LE((damaged.readUInt32LE(directory + 16) ^ 1) >>> 0, directory + 16);
  const file = path.join(f.root, 'damaged.zip');
  fs.writeFileSync(file, damaged);
  assert.throws(() => extractZip(file, path.join(f.root, 'damaged')), /is damaged/);
});
