import assert from 'node:assert/strict';
import { spawnSync } from 'node:child_process';
import { createHash, generateKeyPairSync } from 'node:crypto';
import fs from 'node:fs';
import path from 'node:path';
import test from 'node:test';
import { temporary } from './fixtures.test-helper.mjs';
import { signingKey } from './signing-key.mjs';

test('a signing reference must be a file reference and cannot accompany a path', () => {
  assert.throws(() => signingKey('key.pem', 'op://Vault/item/key.pem'), /Choose one signing key source/);
  for (const value of [undefined, '--help', 'op://Vault/item', 'op://Vault/item/key?attribute=name']) {
    assert.throws(() => signingKey(undefined, value), /reference/);
  }
});

test('an inline PEM key is accepted as one exclusive signing source', () => {
  const { privateKey } = generateKeyPairSync('ml-dsa-65');
  const pem = privateKey.export({ type: 'pkcs8', format: 'pem' });
  assert.equal(signingKey(undefined, undefined, undefined, pem).asymmetricKeyType, 'ml-dsa-65');
  assert.throws(() => signingKey('key.pem', undefined, undefined, pem), /Choose one signing key source/);
  assert.throws(() => signingKey(undefined, 'op://Vault/item/key.pem', undefined, pem), /Choose one signing key source/);
});

test('manifest CLI signs from one document, hides failed output and verifies offline',
  { skip: process.platform === 'win32' }, t => {
    const dir = temporary(t);
    const { publicKey, privateKey } = generateKeyPairSync('ml-dsa-65');
    fs.writeFileSync(path.join(dir, 'reviewed.pem'), publicKey.export({ type: 'spki', format: 'pem' }));
    fs.writeFileSync(path.join(dir, 'fixture.pem'), privateKey.export({ type: 'pkcs8', format: 'pem' }), { mode: 0o600 });
    fs.writeFileSync(path.join(dir, 'artifact.zip'), 'sample');
    fs.writeFileSync(path.join(dir, '.env'), [
      'CANONIC_ML_DSA_OP_ACCOUNT=acme',
      'CANONIC_RELEASE_ML_DSA_PRIVATE_KEY_REF=op://Vault/release/key.pem',
      'CANONIC_RELEASE_ML_DSA_PUBLIC_KEY=reviewed.pem',
    ].join('\n'));
    const op = path.join(dir, 'op');
    const file = path.join(dir, 'artifact.zip.ml-dsa-65.sig');
    const run = action => spawnSync(process.execPath, [
      '--env-file=.env', path.join(import.meta.dirname, 'manifest.mjs'), action,
      'acme', '1.2.3', 'linux', 'artifact.zip', createHash('sha256').update('sample').digest('hex'),
    ], { cwd: dir, env: { PATH: dir }, encoding: 'utf8' });
    fs.writeFileSync(op, '#!/bin/sh\necho sensitive-fixture >&2\necho partial-fixture\nexit 1\n', { mode: 0o755 });
    const failure = run('sign');
    assert.notEqual(failure.status, 0);
    assert.match(failure.stderr, /Cannot read the signing key/);
    assert.doesNotMatch(failure.stdout + failure.stderr, /sensitive-fixture|partial-fixture|op:\/\//);
    assert.equal(fs.existsSync(file), false);
    fs.writeFileSync(op, '#!/bin/sh\n[ "$*" = "read --account acme op://Vault/release/key.pem" ] || exit 1\n/bin/cat fixture.pem\n');
    const other = generateKeyPairSync('ml-dsa-65').publicKey;
    fs.writeFileSync(path.join(dir, 'reviewed.pem'), other.export({ type: 'spki', format: 'pem' }));
    assert.match(run('sign').stderr, /differs from the reviewed/);
    assert.equal(fs.existsSync(file), false);
    fs.writeFileSync(path.join(dir, 'reviewed.pem'), publicKey.export({ type: 'spki', format: 'pem' }));
    const success = run('sign');
    assert.equal(success.status, 0, success.stderr);
    assert.equal(fs.statSync(file).size, 3309);
    fs.writeFileSync(op, '#!/bin/sh\necho called > unexpected\nexit 1\n');
    assert.equal(run('verify').status, 0);
    assert.equal(fs.existsSync(path.join(dir, 'unexpected')), false);

    // Without CANONIC_RELEASE_ML_DSA_PUBLIC_KEY, verify falls back to the committed release key.
    const defaultVerify = spawnSync(process.execPath, [
      path.join(import.meta.dirname, 'manifest.mjs'), 'verify',
      'acme', '1.2.3', 'linux', 'artifact.zip', createHash('sha256').update('sample').digest('hex'),
    ], { cwd: dir, env: { PATH: dir }, encoding: 'utf8' });
    assert.notEqual(defaultVerify.status, 0);
    assert.match(defaultVerify.stderr, /Invalid ML-DSA-65 release signature/);
  });
