import { spawnSync } from 'node:child_process';
import { createHash, createPrivateKey, randomBytes } from 'node:crypto';
import fs from 'node:fs';
import os from 'node:os';
import path from 'node:path';
import { setTimeout as delay } from 'node:timers/promises';
import { debuglog } from 'node:util';

const security = '/usr/bin/security';
const codesign = '/usr/bin/codesign';
const xcrun = '/usr/bin/xcrun';
const developerId = 'anchor apple generic and certificate leaf[field.1.2.840.113635.100.6.1.13] exists';
const fingerprintName = 'CANONIC_MACOS_SIGNING_FINGERPRINT';
const uuid = /^[a-f0-9]{8}(?:-[a-f0-9]{4}){3}-[a-f0-9]{12}$/i;

export function configuredFingerprint(value = process.env[fingerprintName]) {
  if (!/^[a-fA-F0-9]{40}$/.test(value ?? '')) {
    throw new Error(`Set ${fingerprintName} to the independently verified Developer ID certificate SHA-1 fingerprint.`);
  }
  return value.toUpperCase();
}

export async function digest(file) {
  const hash = createHash('sha256');
  for await (const chunk of fs.createReadStream(file)) hash.update(chunk);
  return hash.digest('hex');
}

function invoke(program, args, { env, input, timeout = 60_000 } = {}) {
  const result = spawnSync(program, args, { env, input, timeout, killSignal: 'SIGKILL', encoding: 'utf8' });
  return { ok: result.status === 0, status: result.status, stdout: result.stdout ?? '', stderr: result.stderr ?? '' };
}

function requiredCommand(run, program, args, message, options, { reportStderr = false } = {}) {
  const result = run(program, args, options);
  if (!result.ok) {
    const detail = reportStderr ? result.stderr?.trim().slice(0, 500) : '';
    throw new Error(detail ? `${message} (${detail})` : message);
  }
  return result;
}

function keychainInput(command, message, run) {
  // security accepts one interactive command on stdin. Keep passphrases out of argv.
  const line = command.map(arg => {
    if (/[\x00\r\n]/.test(arg)) throw new Error(message);
    return '"' + arg.replace(/["\\]/g, '\\$&') + '"';
  }).join(' ');
  if (Buffer.byteLength(line) >= 4095) throw new Error(message);
  requiredCommand(run, security, ['-i', '-q'], message, { input: `${line}\n` });
}

// Credential files are private, never replace an existing path, and live only while used.
function withPrivateFile(file, data, use) {
  fs.writeFileSync(file, data, { flag: 'wx', mode: 0o600 });
  try {
    return use();
  } finally {
    fs.unlinkSync(file);
  }
}

function isApplePrivateKey(pem = '') {
  if (!/^-----BEGIN PRIVATE KEY-----\r?\n(?:[A-Za-z0-9+/=]+\r?\n)+-----END PRIVATE KEY-----(?:\r?\n)?$/.test(pem)) return false;
  try {
    const key = createPrivateKey(pem);
    return key.asymmetricKeyType === 'ec' && key.asymmetricKeyDetails.namedCurve === 'prime256v1';
  } catch {
    return false;
  }
}

function credentials(env) {
  const take = name => {
    const value = env[name];
    delete env[name];
    return value;
  };
  const base64 = take('CANONIC_MACOS_SIGNING_P12_BASE64');
  const password = take('CANONIC_MACOS_SIGNING_P12_PASSWORD');
  const key = take('CANONIC_APPLE_NOTARY_PRIVATE_KEY');
  // Node's child-process tracing must stay off when passing passwords on stdin.
  if (debuglog('child_process').enabled) {
    throw new Error('Disable child process tracing before release signing.');
  }
  const encoded = base64?.replace(/[ \t\r\n]/g, '') ?? '';
  const p12 = Buffer.from(encoded, 'base64');
  if (p12.length === 0 || p12.toString('base64') !== encoded) {
    throw new Error('Set CANONIC_MACOS_SIGNING_P12_BASE64 to the base64-encoded PKCS#12 export.');
  }
  if (!/^[\x20-\x7e]+$/.test(password ?? '')) {
    throw new Error('Set CANONIC_MACOS_SIGNING_P12_PASSWORD to the raw, single-line ASCII export password.');
  }
  if (!isApplePrivateKey(key)) {
    throw new Error('Set CANONIC_APPLE_NOTARY_PRIVATE_KEY to the multiline App Store Connect Team API private key (.p8).');
  }
  const keyId = env.CANONIC_APPLE_NOTARY_KEY_ID;
  const issuer = env.CANONIC_APPLE_NOTARY_ISSUER_ID;
  if (!/^[A-Z0-9]{10}$/.test(keyId ?? '') || !uuid.test(issuer ?? '')) {
    throw new Error('Configure CANONIC_APPLE_NOTARY_KEY_ID and CANONIC_APPLE_NOTARY_ISSUER_ID for the App Store Connect Team API key.');
  }
  return { p12, password, key, keyId, issuer, fingerprint: configuredFingerprint(env[fingerprintName] ?? '') };
}

async function withKeychain(directory, config, run, callback) {
  const p12 = path.join(directory, 'identity.p12');
  const keychain = path.join(directory, 'signing.keychain-db');
  const keychainPassword = randomBytes(32).toString('hex');
  try {
    keychainInput(['create-keychain', '-p', keychainPassword, keychain], 'Cannot create the release keychain.', run);
    const { stdout: searchList } = requiredCommand(run, security, ['list-keychains', '-d', 'user'], 'Cannot inspect the user keychain search list.');
    const existing = [...(searchList ?? '').matchAll(/"([^"]+)"/g)].map(([, entry]) => entry).filter(entry => entry !== keychain);
    requiredCommand(run, security, ['list-keychains', '-d', 'user', '-s', keychain, ...existing], 'Cannot add the release keychain to the search list.');
    keychainInput(['unlock-keychain', '-p', keychainPassword, keychain], 'Cannot unlock the release keychain.', run);
    requiredCommand(run, security, ['set-keychain-settings', '-l', '-u', '-t', '3600', keychain], 'Cannot configure the release keychain.');
    withPrivateFile(p12, config.p12, () => keychainInput(['import', p12, '-k', keychain, '-f', 'pkcs12', '-x', '-T', codesign,
      '-P', config.password], 'Cannot import the release signing identity.', run));
    const { stdout } = requiredCommand(run, security, ['find-identity', '-v', '-p', 'codesigning', keychain], 'Cannot inspect the release keychain.');
    const identities = stdout.matchAll(/^\s*\d+\) ([0-9A-Fa-f]{40}) "Developer ID Application: Canonic Inc\. \([A-Z0-9]{10}\)"\s*$/gm);
    if (!identities.some(([, fingerprint]) => fingerprint.toUpperCase() === config.fingerprint)) {
      throw new Error('The release keychain lacks the pinned Canonic Developer ID Application identity.');
    }
    keychainInput(['set-key-partition-list', '-S', 'apple-tool:,apple:,codesign:', '-s', '-k', keychainPassword, keychain], 'Cannot authorize codesign in the release keychain.', run);
    const sign = (file, entitlements) => {
      requiredCommand(run, codesign, ['--force', '--sign', config.fingerprint, '--keychain', keychain, '--options', 'runtime',
        '--timestamp', ...(entitlements ? ['--entitlements', entitlements] : []), file], `Cannot sign ${path.basename(file)}.`, undefined, { reportStderr: true });
      verifyReleaseCode(file, config.fingerprint, { run });
    };
    await callback(sign);
  } finally {
    if (fs.existsSync(keychain)) {
      try {
        requiredCommand(run, security, ['lock-keychain', keychain], 'Cannot lock the disposable release keychain.');
      } finally {
        // security delete-keychain also removes the keychain from the user's search list.
        requiredCommand(run, security, ['delete-keychain', keychain], 'Cannot delete the disposable release keychain.');
      }
    }
  }
}

export function verifyReleaseCode(file, fingerprint, { deep = false, run = invoke } = {}) {
  // Fingerprints bind the exact leaf, independently of what the signing keychain imported.
  const leaf = fingerprint ? ` and certificate leaf = H"${configuredFingerprint(fingerprint)}"` : '';
  const verify = args => requiredCommand(run, codesign, ['--verify', '--strict', '--all-architectures', ...args, file], `Signature verification failed for ${path.basename(file)}.`);
  verify(['-R', `=${developerId}${leaf}`]);
  if (deep) verify(['--deep']);
  if (fingerprint) {
    const { stderr } = requiredCommand(run, codesign, ['--display', '--verbose=4', file], `Cannot inspect ${path.basename(file)}.`);
    if (!/^Authority=Developer ID Application: Canonic Inc\. \([A-Z0-9]{10}\)$/m.test(stderr) ||
        !/^CodeDirectory .*flags=.*\(.*\bruntime\b.*\)/m.test(stderr) || !/^Timestamp=\S/m.test(stderr)) {
      throw new Error(`Missing Canonic hardened runtime or secure timestamp for ${path.basename(file)}.`);
    }
  }
}

// Preserve pinned third-party components with a Developer ID signature. An
// ad hoc signature is replaceable; a damaged identity signature is an error.
export function hasVendorSignature(file, { deep = false, run = invoke } = {}) {
  const { ok, stderr } = run(codesign, ['--display', '--verbose=4', file]);
  if (!ok && stderr.includes('code object is not signed at all')) return false;
  if (ok && /^Signature=adhoc$/m.test(stderr)) return false;
  verifyReleaseCode(file, undefined, { deep, run });
  return true;
}

export function verifyStaple(app, run = invoke) {
  requiredCommand(run, xcrun, ['stapler', 'validate', app], 'The packaged app lacks a valid stapled notarization ticket.');
}

async function stapleApp(app, id, run, wait) {
  // Acceptance can precede ticket availability. Retry the same app on a
  // lookup error, without signing or submitting another copy.
  for (const backoff of [0, 5_000, 10_000, 20_000, 40_000, 80_000, 120_000]) {
    if (backoff) await wait(backoff);
    const result = run(xcrun, ['stapler', 'staple', app]);
    if (result.ok) {
      verifyStaple(app, run);
      return;
    }
    if (result.status !== 68 &&
        !(result.status === 65 && /record not found/i.test(`${result.stdout}\n${result.stderr}`))) break;
  }
  throw new Error(`Cannot staple the app from notarization ${id}.`);
}

export async function withReleaseSigning(callback, { env = process.env, run = invoke, wait = delay } = {}) {
  const config = credentials(env);
  const directory = fs.realpathSync(fs.mkdtempSync(path.join(os.tmpdir(), 'canonic-release-signing-')));
  try {
    const notarize = async (payload, app) => {
      const archive = path.join(directory, 'notarize.zip');
      const keyPath = path.join(directory, 'AuthKey.p8');
      requiredCommand(run, '/usr/bin/ditto', ['-c', '-k', '--sequesterRsrc', '--keepParent', payload, archive], 'Cannot prepare the notarization ZIP.');
      const result = withPrivateFile(keyPath, config.key, () => run(xcrun, ['notarytool', 'submit', archive, '--key', keyPath,
        '--key-id', config.keyId, '--issuer', config.issuer, '--wait', '--timeout', '45m', '--output-format', 'json', '--no-progress'],
      { timeout: 2_760_000 }));
      let report;
      try { report = JSON.parse(result.stdout); } catch { /* command diagnostics may contain credential details */ }
      const id = typeof report?.id === 'string' && uuid.test(report.id) ? report.id.toLowerCase() : undefined;
      if (!result.ok || report?.status !== 'Accepted' || !id) {
        throw new Error(`Apple did not accept the notarization submission${id ? ` (${id})` : ''}.`);
      }
      if (app) await stapleApp(app, id, run, wait);
      return id;
    };
    return await callback({ fingerprint: config.fingerprint, notarize,
      withKeychain: sign => withKeychain(directory, config, run, sign) });
  } finally {
    fs.rmSync(directory, { recursive: true, force: true });
  }
}
