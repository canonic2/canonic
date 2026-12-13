// Authenticode signing with Azure Artifact Signing, and the check every
// signed Windows executable must pass. Microsoft holds the key and renews the
// certificate daily, so trust is pinned to the certificate profile's own
// identifier, which stays the same across renewals, not to a fingerprint.

import { spawnSync } from 'node:child_process';
import { createHash } from 'node:crypto';
import fs from 'node:fs';
import os from 'node:os';
import path from 'node:path';
import { fileURLToPath } from 'node:url';

const TIMESTAMP_SERVER = 'http://timestamp.acs.microsoft.com';
// Every Artifact Signing public trust certificate carries this usage.
const PUBLIC_TRUST = '1.3.6.1.4.1.311.97.1.0';
const CLIENT = {
  url: 'https://www.nuget.org/api/v2/package/Microsoft.ArtifactSigning.Client/1.0.151',
  sha256: '35375a4bc4e1102da729fc3d8d9925f774c3baae6b8b7ff6398d948ca9ab0d8a',
  dlib: ['bin', 'x64', 'Azure.CodeSigning.Dlib.dll'],
  runtime: 10,
};
// The oldest Windows SDK whose SignTool loads the signing client.
const MINIMUM_SDK = [10, 0, 22621, 0];

export const SETTINGS = {
  endpoint: 'CANONIC_WINDOWS_SIGNING_ENDPOINT',
  account: 'CANONIC_WINDOWS_SIGNING_ACCOUNT',
  profile: 'CANONIC_WINDOWS_SIGNING_PROFILE',
  publisherId: 'CANONIC_WINDOWS_SIGNING_PUBLISHER_ID',
};

function invoke(program, args, { env = process.env, timeout = 300_000 } = {}) {
  const result = spawnSync(program, args, { env, timeout, killSignal: 'SIGKILL', encoding: 'utf8', stdio: ['ignore', 'pipe', 'pipe'] });
  return { ok: result.status === 0, stdout: result.stdout ?? '', stderr: result.error?.message ?? result.stderr ?? '' };
}

/** The trusted certificate profile identifier, or an error naming its setting. */
export function configuredPublisher(value = process.env[SETTINGS.publisherId]) {
  const id = value?.trim() ?? '';
  if (!/^1\.3\.6\.1\.4\.1\.311\.97(\.\d+){2,}$/.test(id) || id === PUBLIC_TRUST) {
    throw new Error(`Set ${SETTINGS.publisherId} to the certificate profile's identifier (1.3.6.1.4.1.311.97. and its own numbers).`);
  }
  return id;
}

/** The complete signing configuration, or an error naming the first bad setting. */
export function signingConfig(env = process.env) {
  const value = name => env[SETTINGS[name]]?.trim() ?? '';
  const endpoint = value('endpoint').replace(/\/$/, '');
  if (!/^https:\/\/[a-z0-9-]+\.codesigning\.azure\.net$/.test(endpoint)) {
    throw new Error(`Set ${SETTINGS.endpoint} to the account's region endpoint (https://<region>.codesigning.azure.net).`);
  }
  for (const name of ['account', 'profile']) {
    if (!/^[A-Za-z0-9][A-Za-z0-9-]*$/.test(value(name))) {
      throw new Error(`Set ${SETTINGS[name]} to the Artifact Signing ${name === 'account' ? 'account' : 'certificate profile'} name.`);
    }
  }
  return { endpoint, account: value('account'), profile: value('profile'), publisherId: configuredPublisher(value('publisherId')) };
}

function compareVersions(left, right) {
  for (let index = 0; index < 4; index++) {
    if (left[index] !== right[index]) return left[index] - right[index];
  }
  return 0;
}

/** SignTool from the newest installed Windows SDK that supports the client. */
export function findSignTool(env = process.env) {
  const bin = path.join(env['ProgramFiles(x86)'] ?? 'C:\\Program Files (x86)', 'Windows Kits', '10', 'bin');
  const versions = (fs.existsSync(bin) ? fs.readdirSync(bin) : [])
    .filter(name => /^\d+\.\d+\.\d+\.\d+$/.test(name) && fs.existsSync(path.join(bin, name, 'x64', 'signtool.exe')))
    .map(name => name.split('.').map(Number))
    .filter(version => compareVersions(version, MINIMUM_SDK) >= 0)
    .sort(compareVersions);
  if (!versions.length) {
    throw new Error(`Install the Windows SDK ${MINIMUM_SDK.join('.')} or newer. SignTool was not found in ${bin}.`);
  }
  return path.join(bin, versions.at(-1).join('.'), 'x64', 'signtool.exe');
}

/** Windows' own executable, never one of the same name on PATH. */
export function systemProgram(env, ...parts) {
  return path.join(env.SystemRoot ?? 'C:\\Windows', 'System32', ...parts);
}

async function download(url) {
  const response = await fetch(url, { signal: AbortSignal.timeout(120_000) });
  if (!response.ok) throw new Error(`Downloading the Artifact Signing client failed with HTTP ${response.status}.`);
  return Buffer.from(await response.arrayBuffer());
}

/** Downloads the pinned signing client into `directory` and returns its library. */
export async function prepareClient(directory, { env = process.env, run = invoke, fetchClient = download } = {}) {
  const bytes = await fetchClient(CLIENT.url);
  if (createHash('sha256').update(bytes).digest('hex') !== CLIENT.sha256) {
    throw new Error('The downloaded Artifact Signing client does not match its pinned digest.');
  }
  const archive = path.join(directory, 'client.zip');
  fs.writeFileSync(archive, bytes);
  const extracted = run(systemProgram(env, 'tar.exe'), ['-xf', archive, '-C', directory, 'bin/x64'], { env });
  const library = path.join(directory, ...CLIENT.dlib);
  if (!extracted.ok || !fs.existsSync(library)) throw new Error('Cannot extract the Artifact Signing client.');
  return library;
}

const INSPECT = `
$ErrorActionPreference = 'Stop'
$signature = Get-AuthenticodeSignature -LiteralPath $env:CANONIC_INSPECT_FILE
$usages = @($signature.SignerCertificate.Extensions |
  Where-Object { $_ -is [Security.Cryptography.X509Certificates.X509EnhancedKeyUsageExtension] } |
  ForEach-Object { $_.EnhancedKeyUsages } | ForEach-Object { $_.Value })
@{ status = [string]$signature.Status; subject = [string]$signature.SignerCertificate.Subject;
   usages = $usages; timestamped = $null -ne $signature.TimeStamperCertificate } | ConvertTo-Json -Compress
`;

/** What Windows reports about `file`'s signature. */
export function inspectSignature(file, { env = process.env, run = invoke } = {}) {
  // PowerShell 7 exports a module path that stops Windows PowerShell from
  // loading its own signature cmdlet.
  const clean = Object.fromEntries(Object.entries(env).filter(([name]) => name.toUpperCase() !== 'PSMODULEPATH'));
  const result = run(systemProgram(env, 'WindowsPowerShell', 'v1.0', 'powershell.exe'),
    ['-NoProfile', '-NonInteractive', '-Command', INSPECT],
    { env: { ...clean, CANONIC_INSPECT_FILE: path.resolve(file) } });
  if (!result.ok) throw new Error(`Cannot inspect the signature of ${path.basename(file)}: ${result.stderr.trim().slice(0, 500)}`);
  const { status, subject, usages, timestamped } = JSON.parse(result.stdout);
  return { status, subject, usages: [usages ?? []].flat(), timestamped };
}

/** Whether `file` carries a valid signature, refusing a damaged or untrusted one. */
export function hasVendorSignature(file, { inspect = inspectSignature, ...options } = {}) {
  const { status } = inspect(file, options);
  if (status !== 'Valid' && status !== 'NotSigned') throw new Error(`${path.basename(file)} has an invalid signature (${status}).`);
  return status === 'Valid';
}

/** Requires a valid, timestamped signature from the trusted certificate profile. */
export function verifySigned(file, publisherId, { inspect = inspectSignature, ...options } = {}) {
  const trusted = configuredPublisher(publisherId ?? '');
  const { status, usages, timestamped } = inspect(file, options);
  const name = path.basename(file);
  if (status !== 'Valid') throw new Error(`${name} has no valid Authenticode signature (${status}).`);
  if (!usages.includes(PUBLIC_TRUST) || !usages.includes(trusted)) throw new Error(`${name} is not signed by the trusted Canonic certificate profile.`);
  // The certificate lasts three days; the timestamp keeps the signature valid.
  if (!timestamped) throw new Error(`The signature of ${name} has no timestamp.`);
}

/** Signs and timestamps `files` in place, then checks each of them. */
export async function signFiles(files, {
  env = process.env, platform = process.platform, run = invoke, prepare = prepareClient,
  signTool = findSignTool, verify = verifySigned,
} = {}) {
  if (platform !== 'win32') throw new Error('Windows signing requires Windows.');
  if (!files.length) throw new Error('Name the files to sign.');
  const config = signingConfig(env);
  const tool = signTool(env);
  const directory = fs.mkdtempSync(path.join(os.tmpdir(), 'canonic-windows-signing-'));
  try {
    const library = await prepare(directory, { env, run });
    const metadata = path.join(directory, 'metadata.json');
    fs.writeFileSync(metadata, JSON.stringify({
      Endpoint: config.endpoint, CodeSigningAccountName: config.account, CertificateProfileName: config.profile,
      // Use the Azure CLI login that the developer or Azure/login set up.
      ExcludeCredentials: ['EnvironmentCredential', 'ManagedIdentityCredential', 'WorkloadIdentityCredential', 'SharedTokenCacheCredential',
        'VisualStudioCredential', 'VisualStudioCodeCredential', 'AzurePowerShellCredential',
        'AzureDeveloperCliCredential', 'InteractiveBrowserCredential'],
    }));
    const signed = run(tool, ['sign', '/v', '/fd', 'SHA256', '/tr', TIMESTAMP_SERVER, '/td', 'SHA256',
      '/dlib', library, '/dmdf', metadata, ...files.map(file => path.resolve(file))], { env });
    if (!signed.ok) {
      // The client's stack trace would push the actual cause out of the excerpt.
      const detail = `${signed.stdout}\n${signed.stderr}`.split(/\r?\n/)
        .filter(line => line.trim() && !/^\s+(at |--- End of )/.test(line)).join('\n').slice(-1000);
      // SignTool stops silently when the client cannot load its runtime.
      if (!detail) throw new Error(`Artifact Signing could not start. Install the x64 .NET ${CLIENT.runtime} runtime.`);
      throw new Error(`Artifact Signing failed. Check the Azure login, the signer role and the signing settings.\n${detail}`);
    }
  } finally {
    fs.rmSync(directory, { recursive: true, force: true });
  }
  for (const file of files) verify(file, config.publisherId, { env });
  return config;
}

async function main([operation, ...files]) {
  if (operation === 'check' && !files.length) {
    signingConfig();
    findSignTool();
  } else if (operation === 'sign' && files.length) {
    await signFiles(files);
    for (const file of files) console.log(`Signed ${path.basename(file)}`);
  } else if (operation === 'verify' && files.length) {
    const publisher = configuredPublisher();
    for (const file of files) verifySigned(file, publisher);
  } else if (operation === 'inspect' && files.length === 1) {
    console.log(JSON.stringify(inspectSignature(files[0]), null, 2));
  } else {
    throw new Error('Usage: node release/windows/signing.mjs check | sign FILE... | verify FILE... | inspect FILE');
  }
}

if (process.argv[1] && path.resolve(process.argv[1]) === fileURLToPath(import.meta.url)) {
  main(process.argv.slice(2)).catch(error => {
    console.error(error.message);
    process.exitCode = 1;
  });
}
