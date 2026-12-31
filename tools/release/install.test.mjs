import assert from 'node:assert/strict';
import { generateKeyPairSync } from 'node:crypto';
import { defaultReleaseKey, signRelease, verifyRelease } from './manifest.mjs';
import fs from 'node:fs';
import path from 'node:path';
import test from 'node:test';

import { workDirectory } from './candidate.mjs';
import { COMMIT, CONFIGS, RUN, VERSION, fixtureProduct, initializeReply, temporary, writeTarget } from './fixtures.test-helper.mjs';
import { checkEntries, installCandidate } from './install.mjs';

const LINUX = 'x86_64-unknown-linux-gnu';
const quiet = () => {};

function signFixture(root, product, target, archive) {
  const { privateKey, publicKey } = generateKeyPairSync('ml-dsa-65');
  const pin = defaultReleaseKey(root);
  const secret = path.join(root, 'test.pem');
  fs.mkdirSync(path.dirname(pin), { recursive: true });
  fs.writeFileSync(pin, publicKey.export({ type: 'spki', format: 'pem' }));
  fs.writeFileSync(secret, privateKey.export({ type: 'pkcs8', format: 'pem' }), { mode: 0o600 });
  const record = { product, target, version: VERSION, file: archive.archive, sha256: archive.sha256 };
  signRelease(record, pin, secret);
  return { pin, record };
}

/**
 * A downloaded candidate for this product's Linux x64 target, a fake Cosign
 * that accepts or refuses every signature, and the paths a test checks.
 */
function setup(t, name, { cosign = 0, extra, serve, config } = {}) {
  const root = temporary(t);
  const subject = fixtureProduct(root, name, config);
  const work = workDirectory(subject, VERSION);
  fs.mkdirSync(path.join(work, 'artifacts'), { recursive: true });
  fs.writeFileSync(path.join(work, 'run.json'), JSON.stringify({ commit: COMMIT, run: RUN }));
  const calls = path.join(root, 'calls.log');
  const target = writeTarget(path.join(work, 'artifacts'), subject, LINUX, { calls, extra, serve });
  const signed = signFixture(root, name, LINUX, target);
  const tools = path.join(root, 'mock-bin');
  fs.mkdirSync(tools);
  fs.writeFileSync(path.join(tools, 'cosign'), `#!/bin/sh\necho "$@" >> '${path.join(root, 'cosign.log')}'\nexit ${cosign}\n`, { mode: 0o755 });
  const key = path.join(root, 'release.pub');
  fs.writeFileSync(key, 'public key');
  const env = { CANONIC_LINUX_SIGNING_PUBLIC_KEY: key };
  const previous = process.env.PATH;
  process.env.PATH = `${tools}${path.delimiter}${previous}`;
  t.after(() => { process.env.PATH = previous; });
  const prefix = path.join(root, 'prefix');
  const install = (overrides = {}) => installCandidate({
    product: subject, version: VERSION, root, prefix, env, platform: 'linux', arch: 'x64', log: quiet, ...overrides,
  });
  return { root, prefix, calls, target, install, ...signed };
}

test('every install verifies the ML-DSA signature with the committed key by default and enforces an optional override', async t => {
  const { target, root, prefix, install, calls, pin, record } = setup(t, 'acme');
  const installed = path.join(prefix, 'bin', 'acme');
  const signature = target.archive + '.ml-dsa-65.sig';
  const bytes = fs.readFileSync(signature);

  // Missing signature is refused with a clear message before running or modifying anything.
  fs.rmSync(signature);
  await assert.rejects(install(), error => {
    assert.match(error.message, /Missing ML-DSA-65 release signature/);
    assert.match(error.message, /ml-dsa-65\.sig/);
    assert.match(error.message, new RegExp(`acme ${VERSION.replaceAll('.', '\\.')} \\(${LINUX}\\)`));
    assert.doesNotMatch(error.message, /ENOENT/);
    return true;
  });
  assert.equal(fs.existsSync(calls), false);
  fs.writeFileSync(signature, bytes);

  for (const change of [{ product: 'other' }, { version: '9.8.7' }, { target: 'other' }, { sha256: '0'.repeat(64) }]) {
    assert.throws(() => verifyRelease({ ...record, ...change }, pin), /ML-DSA-65/);
  }

  // With CANONIC_RELEASE_ML_DSA_PUBLIC_KEY unset, install uses the committed key.
  await install();
  assert.equal(fs.existsSync(installed), true);
  fs.writeFileSync(installed, 'previous');

  // Truncated signature is refused and leaves the installed binary untouched.
  fs.truncateSync(signature, 32);
  await assert.rejects(install(), /signature size/);
  assert.equal(fs.readFileSync(installed, 'utf8'), 'previous');
  fs.writeFileSync(signature, bytes);

  // A matching override key (relative in .env or absolute in env) is accepted.
  const matching = path.join(root, 'reviewed.pem');
  fs.copyFileSync(pin, matching);
  fs.writeFileSync(path.join(root, '.env'), 'CANONIC_RELEASE_ML_DSA_PUBLIC_KEY="reviewed.pem"\n');
  await install();
  fs.writeFileSync(installed, 'previous');

  // Mismatched, missing, and non-key override files are refused without touching the installed binary.
  const other = generateKeyPairSync('ml-dsa-65').publicKey;
  const mismatch = path.join(root, 'other.pem');
  fs.writeFileSync(mismatch, other.export({ type: 'spki', format: 'pem' }));
  const missingKey = path.join(root, 'missing.pem');
  const invalidKey = path.join(root, 'invalid.pem');
  fs.writeFileSync(invalidKey, 'not a key');
  const linuxKey = path.join(root, 'release.pub');
  for (const [override, check] of [
    [mismatch, error => {
      assert.match(error.message, /does not match the committed release public key/);
      assert.ok(error.message.includes(mismatch), error.message);
      assert.ok(error.message.includes(pin), error.message);
      return true;
    }],
    [missingKey, /Cannot load ML-DSA-65 release public key/],
    [invalidKey, /Cannot load ML-DSA-65 release public key/],
  ]) {
    await assert.rejects(
      install({ env: { CANONIC_LINUX_SIGNING_PUBLIC_KEY: linuxKey, CANONIC_RELEASE_ML_DSA_PUBLIC_KEY: override } }),
      check,
    );
    assert.equal(fs.readFileSync(installed, 'utf8'), 'previous');
  }
});

test('archive entries must stay inside the archive folder', () => {
  assert.deepEqual(checkEntries('acme-1/\nacme-1/acme\n', 'acme-1'), ['acme-1/', 'acme-1/acme']);
  for (const listing of ['acme-1/../evil\n', '/etc/passwd\n', 'other/acme\n', 'acme-1//acme\n', '']) {
    assert.throws(() => checkEntries(listing, 'acme-1'));
  }
});

test('installs the signed candidate bytes and runs the configured registration', async t => {
  const { prefix, calls, root, target, install } = setup(t, 'acme');
  const result = await install();

  const installed = path.join(prefix, 'bin', 'acme');
  assert.equal(result.installed, installed);
  assert.deepEqual([result.run, result.commit], [RUN, COMMIT]);
  assert.equal(fs.readdirSync(path.join(prefix, 'bin')).join(), 'acme', 'no staging left behind');
  assert.deepEqual(fs.readFileSync(calls, 'utf8').trim().split('\n'), ['--version', `register ${installed}`]);
  const verified = fs.readFileSync(path.join(root, 'cosign.log'), 'utf8');
  assert.match(verified, /verify-blob --key \S+release\.pub --bundle \S+\.sigstore\.json/);
  assert.ok(verified.trim().endsWith(target.archive));
});

test('optional executables are installed on request and kept at the same version afterwards', async t => {
  const { prefix, install } = setup(t, 'acme', { extra: { 'acme-helper': 'new helper' } });
  const bin = path.join(prefix, 'bin');
  await install();
  assert.deepEqual(fs.readdirSync(bin), ['acme']);

  await install({ extras: ['acme-helper'] });
  assert.equal(fs.readFileSync(path.join(bin, 'acme-helper'), 'utf8'), 'new helper');

  fs.writeFileSync(path.join(bin, 'acme-helper'), 'old helper');
  await install();
  assert.equal(fs.readFileSync(path.join(bin, 'acme-helper'), 'utf8'), 'new helper');
  await assert.rejects(install({ extras: ['acme-other'] }), /no optional executable acme-other; it has acme-helper/);
});

test('an archive without a requested optional executable leaves the installation alone', async t => {
  const { prefix, install } = setup(t, 'acme');
  fs.mkdirSync(path.join(prefix, 'bin'), { recursive: true });
  fs.writeFileSync(path.join(prefix, 'bin', 'acme'), 'previous');
  await assert.rejects(install({ extras: ['acme-helper'] }), /has no acme-helper/);
  assert.equal(fs.readFileSync(path.join(prefix, 'bin', 'acme'), 'utf8'), 'previous');
});

test('a refused signature or changed archive leaves the installed executable alone', async t => {
  const refused = setup(t, 'acme', { cosign: 1 });
  fs.mkdirSync(path.join(refused.prefix, 'bin'), { recursive: true });
  fs.writeFileSync(path.join(refused.prefix, 'bin', 'acme'), 'previous');
  await assert.rejects(refused.install(), /Cosign signature verification failed/);
  assert.equal(fs.readFileSync(path.join(refused.prefix, 'bin', 'acme'), 'utf8'), 'previous');
  assert.equal(fs.readdirSync(path.join(refused.prefix, 'bin')).join(), 'acme');

  const changed = setup(t, 'acme');
  fs.appendFileSync(changed.target.archive, 'tampered');
  await assert.rejects(changed.install(), /does not match its candidate record/);
  assert.equal(fs.existsSync(path.join(changed.prefix, 'bin', 'acme')), false);
});

test('installation needs the trusted public key and a downloaded candidate', async t => {
  const { install, root } = setup(t, 'acme');
  await assert.rejects(install({ env: {} }), /CANONIC_LINUX_SIGNING_PUBLIC_KEY/);
  await assert.rejects(install({ version: '9.9.9' }), /No Acme 9\.9\.9 candidate.*cli\.mjs candidate packages\/acme 9\.9\.9/);
  await assert.rejects(install({ platform: 'freebsd' }), /supports macOS, Linux and Windows/);
  assert.equal(fs.existsSync(path.join(root, 'cosign.log')), false);
});

test('a Windows candidate installs only with the trusted profile\'s signature on every executable', async t => {
  const root = temporary(t);
  const subject = fixtureProduct(root, 'acme');
  const work = workDirectory(subject, VERSION);
  fs.mkdirSync(path.join(work, 'artifacts'), { recursive: true });
  fs.writeFileSync(path.join(work, 'run.json'), JSON.stringify({ commit: COMMIT, run: RUN }));
  const target = writeTarget(path.join(work, 'artifacts'), subject, 'aarch64-pc-windows-msvc',
    { extra: { 'acme-helper.exe': 'new helper' } });
  const { folder, sha256 } = target;
  signFixture(root, subject.name, 'aarch64-pc-windows-msvc', target);
  const publisherId = '1.3.6.1.4.1.311.97.990309390.766961637.194916062.941502583';
  const evidence = path.join(folder, 'windows-signing.json');
  fs.writeFileSync(evidence, JSON.stringify({ publisherId, sha256 }));
  const bin = path.join(root, 'prefix', 'bin');
  fs.mkdirSync(bin, { recursive: true });
  fs.writeFileSync(path.join(bin, 'acme.exe'), 'previous');
  const verified = [];
  const install = (overrides = {}) => installCandidate({
    product: { ...subject, afterInstall: [] }, version: VERSION, root, prefix: path.join(root, 'prefix'), extras: ['acme-helper'],
    env: { CANONIC_WINDOWS_SIGNING_PUBLISHER_ID: publisherId }, platform: 'win32', arch: 'arm64', log: quiet,
    verifyWindows: (file, publisher) => verified.push([path.basename(file), publisher]), ...overrides,
  });
  const unchanged = () => {
    assert.deepEqual(fs.readdirSync(bin), ['acme.exe']);
    assert.equal(fs.readFileSync(path.join(bin, 'acme.exe'), 'utf8'), 'previous');
  };

  await assert.rejects(install({ env: {} }), /CANONIC_WINDOWS_SIGNING_PUBLISHER_ID/);
  await assert.rejects(install({ env: { CANONIC_WINDOWS_SIGNING_PUBLISHER_ID: `${publisherId}1` } }), /signing record does not match/);
  await assert.rejects(install({ verifyWindows() { throw new Error('fixture mismatch'); } }), /fixture mismatch/);
  unchanged();

  const { installed } = await install();
  assert.equal(installed, path.join(bin, 'acme.exe'));
  assert.deepEqual(verified, [['acme.exe', publisherId], ['acme-helper.exe', publisherId]]);
  assert.deepEqual(fs.readdirSync(bin).sort(), ['acme-helper.exe', 'acme.exe']);
  assert.match(fs.readFileSync(installed, 'utf8'), /^#!\/bin\/sh/);
});

test('a candidate whose MCP server does not answer as this version is not installed', async t => {
  const reply = version => `[ "$1" = mcp ] && echo '${initializeReply('acme', version)}' && exit`;
  const candidate = serve => {
    const fixture = setup(t, 'acme', { serve, config: { ...CONFIGS.acme, mcpServer: ['mcp', 'serve'] } });
    const installed = path.join(fixture.prefix, 'bin', 'acme');
    fs.mkdirSync(path.dirname(installed), { recursive: true });
    fs.writeFileSync(installed, 'previous');
    return { ...fixture, installed };
  };
  for (const [serve, expected] of [
    [reply('9.9.9'), /MCP server reports acme 9\.9\.9, not 1\.2\.3/],
    ['[ "$1" = mcp ] && exit 3', /MCP server failed its startup check: it stopped with status 3/],
  ]) {
    const { install, installed } = candidate(serve);
    await assert.rejects(install(), expected);
    assert.equal(fs.readFileSync(installed, 'utf8'), 'previous');
    assert.deepEqual(fs.readdirSync(path.dirname(installed)), ['acme']);
  }

  const { install, installed, calls } = candidate(reply(VERSION));
  const lines = [];
  await install({ log: line => lines.push(line) });
  assert.match(lines[0], /MCP server answered initialize as acme 1\.2\.3/);
  assert.deepEqual(fs.readFileSync(calls, 'utf8').trim().split('\n'), ['--version', 'mcp serve', `register ${installed}`]);
});

test('a product with resources replaces them, and platform-only steps skip other hosts', async t => {
  const { prefix, calls, install } = setup(t, 'widget', { extra: { 'share/widget/runner/new.txt': 'new' } });
  fs.mkdirSync(path.join(prefix, 'share/widget/runner'), { recursive: true });
  fs.writeFileSync(path.join(prefix, 'share/widget/runner/old.txt'), 'old');
  await install();
  assert.deepEqual(fs.readdirSync(path.join(prefix, 'share/widget/runner')), ['new.txt']);
  assert.ok(fs.statSync(path.join(prefix, 'bin', 'widget')).isFile());
  // The darwin-only registration does not run on this Linux install.
  assert.deepEqual(fs.readFileSync(calls, 'utf8').trim().split('\n'), ['--version']);
});
