import assert from 'node:assert/strict';
import fs from 'node:fs';
import os from 'node:os';
import path from 'node:path';
import test from 'node:test';
import { digest, signLinuxCandidate, supportedCosign } from './sign.mjs';

const version = '1.2.3';
const commit = 'a'.repeat(40);
const key = 'azurekms://acme-release.vault.azure.net/linux-release';

async function fixture(t, target = 'x86_64-unknown-linux-gnu') {
  const temp = fs.mkdtempSync(path.join(os.tmpdir(), 'release-linux-sign-'));
  t.after(() => fs.rmSync(temp, { recursive: true, force: true }));
  const publicKey = path.join(temp, 'linux-release.pub');
  fs.writeFileSync(publicKey, '-----BEGIN PUBLIC KEY-----\nfixture\n-----END PUBLIC KEY-----\n');
  const dir = path.join(temp, `hub-${target}`);
  fs.mkdirSync(dir);
  const archiveName = `hub-${version}-${target}.tar.gz`;
  const archive = path.join(dir, archiveName);
  fs.writeFileSync(archive, 'verified linux archive bytes');
  const sha256 = await digest(archive);
  fs.writeFileSync(path.join(dir, 'candidate.json'), JSON.stringify({ version, target, commit, archive: archiveName, sha256 }));
  fs.writeFileSync(path.join(dir, `${archiveName}.sha256`), `${sha256}  ${archiveName}\n`);
  fs.writeFileSync(path.join(dir, `${archiveName}.linux.json`), JSON.stringify({
    product: 'hub',
    architecture: target.startsWith('aarch64') ? 'arm64' : 'x64',
    glibc_ceiling: '2.35',
    artifact_sha256: sha256,
  }));
  return {
    dir, archive, sha256, publicKey: fs.realpathSync(publicKey),
    env: { CANONIC_LINUX_SIGNING_KEY: key, CANONIC_LINUX_SIGNING_PUBLIC_KEY: publicKey },
  };
}

test('supportedCosign requires 3.1.3 or newer', () => {
  assert.equal(supportedCosign('{"gitVersion":"v3.1.5"}'), true);
  assert.equal(supportedCosign('{"gitVersion":"v3.1.3"}'), true);
  assert.equal(supportedCosign('{"gitVersion":"v3.1.2"}'), false);
  assert.equal(supportedCosign('not json'), false);
});

test('signLinuxCandidate verifies metadata, signs with Cosign, and verifies the bundle', async t => {
  for (const target of ['x86_64-unknown-linux-gnu', 'aarch64-unknown-linux-gnu']) {
    const f = await fixture(t, target);
    const calls = [];
    const run = (program, args) => {
      assert.equal(program, 'cosign');
      calls.push(args[0]);
      if (args[0] === 'version') return { ok: true, stdout: '{"gitVersion":"v3.1.5"}', stderr: '' };
      if (args[0] === 'sign-blob') {
        assert.equal(args[args.indexOf('--key') + 1], key);
        assert.ok(args.includes('--tlog-upload=false'));
        fs.writeFileSync(args[args.indexOf('--bundle') + 1], '{"mediaType":"application/vnd.dev.sigstore.bundle.v0.3+json"}');
        return { ok: true, stdout: '', stderr: '' };
      }
      if (args[0] === 'verify-blob') {
        assert.equal(args[args.indexOf('--key') + 1], f.publicKey);
        assert.ok(args.includes('--insecure-ignore-tlog=true'));
        return { ok: true, stdout: '', stderr: 'Verified OK\n' };
      }
      assert.fail(`unexpected cosign subcommand ${args[0]}`);
    };
    const result = await signLinuxCandidate(f.dir, 'hub', version, target, commit, { env: f.env, run });
    assert.deepEqual(calls, ['version', 'sign-blob', 'verify-blob']);
    assert.equal(result.sha256, f.sha256);
    assert.equal(fs.existsSync(result.bundle), true);
  }
});

test('signLinuxCandidate refuses tampered archive before signing and deletes bundle on verify failure', async t => {
  const f = await fixture(t);
  fs.writeFileSync(f.archive, 'tampered');
  await assert.rejects(
    signLinuxCandidate(f.dir, 'hub', version, 'x86_64-unknown-linux-gnu', commit, {
      env: f.env,
      run: (_p, args) => args[0] === 'version' ? { ok: true, stdout: '{"gitVersion":"v3.1.5"}' } : assert.fail('must not sign'),
    }),
    /Unexpected build metadata/,
  );

  const f2 = await fixture(t);
  await assert.rejects(
    signLinuxCandidate(f2.dir, 'hub', version, 'x86_64-unknown-linux-gnu', commit, {
      env: f2.env,
      run: (_p, args) => {
        if (args[0] === 'version') return { ok: true, stdout: '{"gitVersion":"v3.1.5"}' };
        if (args[0] === 'sign-blob') {
          fs.writeFileSync(args[args.indexOf('--bundle') + 1], '{}');
          return { ok: true, stdout: '', stderr: '' };
        }
        return { ok: false, stdout: '', stderr: 'signature mismatch' };
      },
    }),
    /signature mismatch/,
  );
  assert.equal(fs.existsSync(`${f2.archive}.sigstore.json`), false);
});
