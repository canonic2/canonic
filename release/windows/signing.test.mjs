import assert from 'node:assert/strict';
import fs from 'node:fs';
import os from 'node:os';
import path from 'node:path';
import test from 'node:test';

import { configuredPublisher, findSignTool, hasVendorSignature, inspectSignature, prepareClient, signFiles, signingConfig, verifySigned } from './signing.mjs';

const PUBLISHER = '1.3.6.1.4.1.311.97.990309390.766961637.194916062.941502583';
const PUBLIC_TRUST = '1.3.6.1.4.1.311.97.1.0';
const ENV = {
  CANONIC_WINDOWS_SIGNING_ENDPOINT: 'https://eus.codesigning.azure.net/',
  CANONIC_WINDOWS_SIGNING_ACCOUNT: 'acme-signing',
  CANONIC_WINDOWS_SIGNING_PROFILE: 'acme-release',
  CANONIC_WINDOWS_SIGNING_PUBLISHER_ID: PUBLISHER,
};

function temporary(t) {
  const root = fs.mkdtempSync(path.join(os.tmpdir(), 'windows-signing-fixture-'));
  t.after(() => fs.rmSync(root, { recursive: true, force: true }));
  return root;
}

test('every signing setting is required and checked', () => {
  assert.deepEqual(signingConfig(ENV), {
    endpoint: 'https://eus.codesigning.azure.net', account: 'acme-signing', profile: 'acme-release', publisherId: PUBLISHER,
  });
  for (const [name, values] of Object.entries({
    CANONIC_WINDOWS_SIGNING_ENDPOINT: ['', 'http://eus.codesigning.azure.net', 'https://eus.codesigning.azure.net.example.com'],
    CANONIC_WINDOWS_SIGNING_ACCOUNT: ['', 'acme"signing'],
    CANONIC_WINDOWS_SIGNING_PROFILE: ['', 'acme release'],
    CANONIC_WINDOWS_SIGNING_PUBLISHER_ID: ['', '1.3.6.1.5.5.7.3.3', PUBLIC_TRUST],
  })) {
    for (const value of values) assert.throws(() => signingConfig({ ...ENV, [name]: value }), new RegExp(name));
  }
  // The usage every Artifact Signing customer shares cannot identify one publisher.
  assert.throws(() => configuredPublisher(PUBLIC_TRUST), /PUBLISHER_ID/);
});

test('verification needs a valid, timestamped signature from the trusted profile', () => {
  const good = { status: 'Valid', usages: ['1.3.6.1.5.5.7.3.3', PUBLIC_TRUST, PUBLISHER], timestamped: true };
  const check = report => verifySigned('acme.exe', PUBLISHER, { inspect: () => ({ ...good, ...report }) });
  check({});
  assert.throws(() => check({ status: 'NotSigned' }), /no valid Authenticode signature \(NotSigned\)/);
  assert.throws(() => check({ status: 'HashMismatch' }), /HashMismatch/);
  assert.throws(() => check({ usages: [PUBLIC_TRUST, `${PUBLISHER}1`] }), /not signed by the trusted/);
  assert.throws(() => check({ usages: [PUBLISHER] }), /not signed by the trusted/);
  assert.throws(() => check({ timestamped: false }), /no timestamp/);
});

test('a bundled vendor executable is signed or unsigned, never damaged', () => {
  const check = status => hasVendorSignature('acme.exe', { inspect: () => ({ status }) });
  assert.equal(check('Valid'), true);
  assert.equal(check('NotSigned'), false);
  assert.throws(() => check('HashMismatch'), /invalid signature \(HashMismatch\)/);
});

test('inspection uses Windows PowerShell without the caller\'s module path', () => {
  const report = inspectSignature('acme.exe', {
    env: { SystemRoot: '/windows', PSModulePath: 'pwsh 7 modules' },
    run(program, args, { env }) {
      assert.equal(program, path.join('/windows', 'System32', 'WindowsPowerShell', 'v1.0', 'powershell.exe'));
      assert.equal(args.join(' ').includes('acme.exe'), false);
      assert.equal(env.CANONIC_INSPECT_FILE, path.resolve('acme.exe'));
      assert.equal(env.PSModulePath, undefined);
      return { ok: true, stdout: JSON.stringify({ status: 'NotSigned', subject: '', usages: null, timestamped: false }) };
    },
  });
  assert.deepEqual(report, { status: 'NotSigned', subject: '', usages: [], timestamped: false });
});

test('the newest supported SignTool is selected', t => {
  const root = temporary(t);
  const add = version => {
    const folder = path.join(root, 'Windows Kits/10/bin', version, 'x64');
    fs.mkdirSync(folder, { recursive: true });
    fs.writeFileSync(path.join(folder, 'signtool.exe'), '');
  };
  const env = { 'ProgramFiles(x86)': root };
  assert.throws(() => findSignTool(env), /Install the Windows SDK/);
  add('10.0.20348.0');
  assert.throws(() => findSignTool(env), /Install the Windows SDK/);
  add('10.0.22621.0');
  add('10.0.26100.0');
  assert.match(findSignTool(env), /10\.0\.26100\.0/);
});

test('a signing client with another digest is never extracted', async t => {
  const root = temporary(t);
  await assert.rejects(prepareClient(root, {
    fetchClient: async () => Buffer.from('changed'), run: () => assert.fail('must not extract'),
  }), /pinned digest/);
  assert.deepEqual(fs.readdirSync(root), []);
});

test('signing timestamps and verifies each file and removes its working files', async () => {
  const verified = [];
  let metadata;
  await signFiles(['acme.exe', 'acme-helper.exe'], {
    env: ENV, platform: 'win32', signTool: () => 'signtool', prepare: async () => 'client.dll',
    run(program, args) {
      assert.equal(program, 'signtool');
      metadata = args[args.indexOf('/dmdf') + 1];
      assert.deepEqual(args, ['sign', '/v', '/fd', 'SHA256', '/tr', 'http://timestamp.acs.microsoft.com', '/td', 'SHA256',
        '/dlib', 'client.dll', '/dmdf', metadata, path.resolve('acme.exe'), path.resolve('acme-helper.exe')]);
      const content = JSON.parse(fs.readFileSync(metadata, 'utf8'));
      assert.deepEqual([content.Endpoint, content.CodeSigningAccountName, content.CertificateProfileName],
        ['https://eus.codesigning.azure.net', 'acme-signing', 'acme-release']);
      assert.equal(content.ExcludeCredentials.includes('AzureCliCredential'), false);
      return { ok: true, stdout: '', stderr: '' };
    },
    verify: (file, publisher) => verified.push([file, publisher]),
  });
  assert.deepEqual(verified, [['acme.exe', PUBLISHER], ['acme-helper.exe', PUBLISHER]]);
  assert.equal(fs.existsSync(path.dirname(metadata)), false);
});

test('a failed signature stops before verification, and other hosts cannot sign', async () => {
  const options = {
    env: ENV, platform: 'win32', signTool: () => 'signtool', prepare: async () => 'client.dll',
    run: () => ({ ok: false, stdout: 'Error: 403 Forbidden', stderr: '' }), verify: () => assert.fail('must not verify'),
  };
  await assert.rejects(signFiles(['acme.exe'], options), /signer role[\s\S]*403 Forbidden/);
  // The client prints its cause before a long stack trace.
  const trace = '   at Acme.Client.SignAsync(String account, CancellationToken token)\r\n'.repeat(40);
  await assert.rejects(signFiles(['acme.exe'], {
    ...options, run: () => ({ ok: false, stdout: `CredentialUnavailableException: Azure CLI not installed\r\n${trace}`, stderr: '' }),
  }), /Azure CLI not installed/);
  // Without its .NET runtime, SignTool exits without a word.
  await assert.rejects(signFiles(['acme.exe'], { ...options, run: () => ({ ok: false, stdout: '', stderr: '' }) }), /\.NET 10 runtime/);
  await assert.rejects(signFiles(['acme.exe'], { ...options, platform: 'linux' }), /requires Windows/);
});
