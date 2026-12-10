import assert from 'node:assert/strict';
import { spawnSync } from 'node:child_process';
import { generateKeyPairSync } from 'node:crypto';
import fs from 'node:fs';
import path from 'node:path';
import test from 'node:test';
import { hasVendorSignature, withReleaseSigning } from './signing.mjs';

const fingerprint = 'A'.repeat(40);
const id = 'aaaaaaaa-bbbb-cccc-dddd-eeeeeeeeeeee';
const identity = 'Developer ID Application: Canonic Inc. (ABC123DE45)';
const p12 = Buffer.from('synthetic PKCS#12 input');
const password = ' test "quoted" \\password ';
const { privateKey: appleKey } = generateKeyPairSync('ec', {
  namedCurve: 'prime256v1', privateKeyEncoding: { type: 'pkcs8', format: 'pem' },
});
const secrets = {
  CANONIC_MACOS_SIGNING_P12_BASE64: p12.toString('base64').replace(/.{16}/g, '$&\r\n'),
  CANONIC_MACOS_SIGNING_P12_PASSWORD: password,
  CANONIC_APPLE_NOTARY_PRIVATE_KEY: appleKey,
};
const variables = {
  CANONIC_MACOS_SIGNING_FINGERPRINT: fingerprint.toLowerCase(),
  CANONIC_APPLE_NOTARY_KEY_ID: 'ABC123DE45',
  CANONIC_APPLE_NOTARY_ISSUER_ID: id.toUpperCase(),
};
const found = { ok: true, stdout: `1) ${fingerprint} "${identity}"\n` };
const details = { ok: true, stderr: `Authority=${identity}\nCodeDirectory v=20500 flags=0x10000(runtime)\nTimestamp=fixture\n` };

function fixture({ identityResult = found, status = 'Accepted', display = details, staplerStatuses = [], importFails = false, signFails = false, existing } = {}) {
  const env = { ...secrets, ...variables };
  let directory;
  const events = [];
  const run = (command, args, options = {}) => {
    const program = path.basename(command);
    const operation = args[0];
    events.push(`${program} ${operation}`);
    for (const [name, value] of Object.entries(secrets)) {
      assert.equal(Object.hasOwn(env, name), false);
      assert.equal(Object.hasOwn(options.env ?? env, name), false);
      assert.ok(args.every(arg => !arg.includes(value)));
    }
    if (program === 'security' && options.input?.startsWith('"create-keychain"')) {
      const keychain = options.input.match(/"([^"]+\/signing\.keychain-db)"\n$/)[1];
      directory = path.dirname(keychain);
      assert.equal(fs.statSync(directory).mode & 0o777, 0o700);
      fs.writeFileSync(path.join(directory, 'signing.keychain-db'), 'fixture keychain');
      if (existing === 'identity.p12') fs.writeFileSync(path.join(directory, existing), 'fixture collision');
    }
    if (program === 'security' && options.input?.startsWith('"import"')) {
      assert.deepEqual(args, ['-i', '-q']);
      assert.ok(options.input.endsWith('"-P" " test \\"quoted\\" \\\\password "\n'));
      const file = path.join(directory, 'identity.p12');
      assert.equal(fs.statSync(file).mode & 0o777, 0o600);
      assert.deepEqual(fs.readFileSync(file), p12);
      if (importFails) return { ok: false, stdout: password, stderr: appleKey };
    }
    if (operation === 'list-keychains') {
      if (args.includes('-s')) {
        assert.deepEqual(args, ['list-keychains', '-d', 'user', '-s', path.join(directory, 'signing.keychain-db'), '/Users/fixture/Library/Keychains/login.keychain-db']);
        return { ok: true, stdout: '' };
      }
      assert.deepEqual(args, ['list-keychains', '-d', 'user']);
      return { ok: true, stdout: '    "/Users/fixture/Library/Keychains/login.keychain-db"\n' };
    }
    if (program === 'security' && options.input?.startsWith('"set-key-partition-list"')) {
      assert.ok(options.input.includes('"apple-tool:,apple:,codesign:"'));
    }
    if (operation === 'find-identity') return identityResult;
    if (operation === 'delete-keychain') {
      assert.equal(fs.existsSync(path.join(directory, 'identity.p12')), existing === 'identity.p12');
      fs.unlinkSync(path.join(directory, 'signing.keychain-db'));
    }
    if (operation === '--force') {
      assert.equal(args[args.indexOf('--sign') + 1], fingerprint);
      assert.equal(args[args.indexOf('--options') + 1], 'runtime');
      assert.ok(args.includes('--timestamp'));
      assert.ok(!args.includes('--timestamp=none'));
      assert.equal(fs.existsSync(path.join(directory, 'identity.p12')), false);
      if (signFails) return { ok: false, status: 1, stdout: '', stderr: 'errSecInternalComponent\n' };
    }
    if (operation === '--verify') {
      assert.ok(args.includes('--strict'));
      assert.ok(args.includes('--all-architectures'));
      assert.match(args[args.indexOf('-R') + 1], new RegExp(fingerprint));
    }
    if (operation === '--display') return display;
    if (program === 'ditto' && existing === 'AuthKey.p8') fs.writeFileSync(path.join(directory, existing), 'fixture collision');
    if (operation === 'notarytool') {
      const file = args[args.indexOf('--key') + 1];
      assert.equal(fs.statSync(file).mode & 0o777, 0o600);
      assert.equal(fs.readFileSync(file, 'utf8'), appleKey);
      assert.deepEqual(events.slice(-4, -1), ['security lock-keychain', 'security delete-keychain', 'ditto -c']);
      return { ok: true, stdout: JSON.stringify({ id: id.toUpperCase(), status }) };
    }
    if (operation === 'stapler') {
      assert.equal(fs.existsSync(path.join(directory, 'AuthKey.p8')), false);
      if (args[1] === 'staple' && staplerStatuses.length) {
        const status = staplerStatuses.shift();
        return { ok: status === 0, status };
      }
    }
    return { ok: true };
  };
  const release = callback => withReleaseSigning(callback, { env, run, wait: async () => {} });
  return { release, events, cleaned: () => !fs.existsSync(directory) };
}

test('the signer imports private temporary files with credentials removed from child process inputs', async () => {
  const f = fixture();
  await f.release(async signer => {
    await signer.withKeychain(sign => sign('/fixture/app'));
    assert.equal(await signer.notarize('/fixture/payload', '/fixture/app'), id);
  });
  assert.deepEqual(f.events.slice(-4), ['ditto -c', 'xcrun notarytool', 'xcrun stapler', 'xcrun stapler']);
  assert.ok(f.cleaned());
});

test('an unpinned identity or missing timestamp fails before notarization and is cleaned up', async () => {
  for (const options of [{ identityResult: { ok: true, stdout: found.stdout.replace(fingerprint, 'B'.repeat(40)) } },
    { display: { ok: true, stderr: details.stderr.replace('Timestamp=fixture', '') } }]) {
    const f = fixture(options);
    await assert.rejects(f.release(async signer => {
      await signer.withKeychain(sign => sign('/fixture/binary'));
      await signer.notarize('/fixture/payload');
    }), /pinned Canonic|secure timestamp/);
    assert.ok(!f.events.includes('xcrun notarytool'));
    assert.ok(f.cleaned());
  }
});

test('a rejected notarization creates no staple and cleans up credentials', async () => {
  const f = fixture({ status: 'Invalid' });
  await assert.rejects(f.release(async signer => {
    await signer.withKeychain(sign => sign('/fixture/binary'));
    await signer.notarize('/fixture/payload', '/fixture/app');
  }), /Apple did not accept/);
  assert.ok(!f.events.includes('xcrun stapler'));
  assert.ok(f.cleaned());
});

test('a delayed Apple ticket is retried without submitting the code again', async () => {
  const f = fixture({ staplerStatuses: [68, 0] });
  await f.release(async signer => {
    await signer.withKeychain(sign => sign('/fixture/binary'));
    assert.equal(await signer.notarize('/fixture/payload', '/fixture/app'), id);
  });
  assert.equal(f.events.filter(event => event === 'xcrun notarytool').length, 1);
  assert.equal(f.events.filter(event => event === 'xcrun stapler').length, 3);
});

test('missing or malformed inputs are scrubbed before running the callback or any command', async () => {
  const invalidInputs = [
    ...Object.keys(secrets).map(name => [name, undefined]),
    ['CANONIC_MACOS_SIGNING_P12_BASE64', 'bm90!'],
    ['CANONIC_MACOS_SIGNING_P12_PASSWORD', `${password}\n`],
    ['CANONIC_APPLE_NOTARY_PRIVATE_KEY', appleKey.replace(/\n/g, '\\n')],
    ['CANONIC_APPLE_NOTARY_PRIVATE_KEY', '-----BEGIN PRIVATE KEY-----\nZmFrZQ==\n-----END PRIVATE KEY-----\n'],
  ];
  const unexpected = () => assert.fail('Invalid credentials must stop signing before commands or callbacks.');
  for (const [name, value] of invalidInputs) {
    const env = { ...secrets, ...variables, [name]: value };
    await assert.rejects(withReleaseSigning(unexpected, { env, run: unexpected }), error => {
      assert.match(error.message, new RegExp(name));
      if (value !== undefined) assert.ok(!error.message.includes(value));
      return true;
    });
    assert.deepEqual(env, variables);
  }
});

test('a malformed PKCS#12 rejected by Keychain is deleted before keychain cleanup', async () => {
  const f = fixture({ importFails: true });
  await assert.rejects(f.release(signer => signer.withKeychain(() => assert.fail('Unexpected signing'))), {
    message: 'Cannot import the release signing identity.',
  });
  assert.deepEqual(f.events.slice(-2), ['security lock-keychain', 'security delete-keychain']);
  assert.ok(f.cleaned());
});

test('credential files cannot overwrite existing paths', async () => {
  for (const existing of ['identity.p12', 'AuthKey.p8']) {
    const f = fixture({ existing });
    await assert.rejects(f.release(async signer => {
      await signer.withKeychain(() => {});
      await signer.notarize('/fixture/payload');
    }), { code: 'EEXIST' });
    assert.ok(!f.events.includes('xcrun notarytool'));
    assert.ok(f.cleaned());
  }
});

test('the tracing guard and signing callback both see a scrubbed process.env', () => {
  const module = new URL('./signing.mjs', import.meta.url);
  const script = `
    import assert from 'node:assert/strict';
    import { withReleaseSigning } from ${JSON.stringify(module.href)};
    const names = ${JSON.stringify(Object.keys(secrets))};
    const run = () => assert.fail('Unexpected signing command');
    const checkEnvironment = () => names.forEach(name => assert.equal(Object.hasOwn(process.env, name), false));
    if (process.env.NODE_DEBUG) {
      await assert.rejects(withReleaseSigning(run, { run }), /Disable child process tracing/);
    } else {
      await withReleaseSigning(checkEnvironment, { run });
    }
    checkEnvironment();`;
  for (const NODE_DEBUG of ['', 'child_process']) {
    const result = spawnSync(process.execPath, ['--input-type=module', '--eval', script], {
      env: { ...variables, ...secrets, NODE_DEBUG }, encoding: 'utf8',
    });
    assert.equal(result.status, 0, result.stderr);
    assert.equal(result.stderr, '');
  }
});

test('a codesign failure reports codesign stderr and cleans up the keychain', async () => {
  const f = fixture({ signFails: true });
  await assert.rejects(f.release(signer => signer.withKeychain(sign => sign('/fixture/hub'))), {
    message: 'Cannot sign hub. (errSecInternalComponent)',
  });
  assert.deepEqual(f.events.slice(-2), ['security lock-keychain', 'security delete-keychain']);
  assert.ok(f.cleaned());
});

test('only an unsigned or ad hoc vendor input is replaceable', () => {
  for (const [ok, stderr] of [[false, 'x: code object is not signed at all'], [true, 'Signature=adhoc\n']]) {
    assert.equal(hasVendorSignature('/fixture/library', { run: () => ({ ok, stderr }) }), false);
  }
  const run = (_, args) => args.includes('--display') ? details : { ok: false };
  assert.throws(() => hasVendorSignature('/fixture/library', { run }), /Signature verification failed/);
});
