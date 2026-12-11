import { spawnSync } from 'node:child_process';
import { createHash } from 'node:crypto';
import fs from 'node:fs';
import path from 'node:path';
import { fileURLToPath } from 'node:url';

const TARGETS = {
  'x86_64-unknown-linux-gnu': 'x64',
  'aarch64-unknown-linux-gnu': 'arm64',
};

function invoke(program, args, { env, timeout = 180_000 } = {}) {
  const result = spawnSync(program, args, { env, timeout, killSignal: 'SIGKILL', encoding: 'utf8', stdio: ['ignore', 'pipe', 'pipe'] });
  return { ok: result.status === 0, status: result.status, stdout: result.stdout ?? '', stderr: result.stderr ?? '' };
}

export async function digest(file) {
  const hash = createHash('sha256');
  for await (const chunk of fs.createReadStream(file)) hash.update(chunk);
  return hash.digest('hex');
}

export function supportedCosign(report) {
  let version = '';
  try { version = JSON.parse(report)?.gitVersion ?? ''; } catch { return false; }
  const match = /^v?(\d+)\.(\d+)\.(\d+)(?:\+[\w.-]+)?$/.exec(version);
  if (!match) return false;
  const [major, minor, patch] = match.slice(1).map(Number);
  return major > 3 || (major === 3 && (minor > 1 || (minor === 1 && patch >= 3)));
}

function signingInputs(env, run) {
  const version = run('cosign', ['version', '--json'], { env });
  if (!version.ok || !supportedCosign(version.stdout)) {
    throw new Error('Install Cosign 3.1.3 or newer and put it on PATH.');
  }
  const key = env.CANONIC_LINUX_SIGNING_KEY?.trim() ?? '';
  const rest = key.startsWith('azurekms://') ? key.slice('azurekms://'.length) : '';
  const slash = rest.indexOf('/');
  if (!rest || slash <= 0 || slash === rest.length - 1) {
    throw new Error('Set CANONIC_LINUX_SIGNING_KEY to an Azure Key Vault key reference (azurekms://<vault>/<key>).');
  }
  const publicKey = env.CANONIC_LINUX_SIGNING_PUBLIC_KEY?.trim() ?? '';
  if (!publicKey || !fs.statSync(publicKey, { throwIfNoEntry: false })?.isFile()) {
    throw new Error('Set CANONIC_LINUX_SIGNING_PUBLIC_KEY to the trusted public key PEM file.');
  }
  return { key, publicKey: fs.realpathSync(publicKey) };
}

export async function signLinuxCandidate(directory, product, version, target, commit, { env = process.env, run = invoke } = {}) {
  const architecture = TARGETS[target];
  if (!architecture || !/^[a-z][a-z0-9-]*$/.test(product) || !/^[0-9][0-9a-zA-Z.+-]*$/.test(version) || !/^[a-f0-9]{40}$/.test(commit)) {
    throw new Error('Expected a Linux release candidate target and its product, version and source SHA.');
  }
  const { key, publicKey } = signingInputs(env, run);
  const folder = path.resolve(directory);
  const archiveName = `${product}-${version}-${target}.tar.gz`;
  const archive = path.join(folder, archiveName);
  const sha256 = await digest(archive);
  const candidate = JSON.parse(fs.readFileSync(path.join(folder, 'candidate.json'), 'utf8'));
  if (candidate.version !== version || candidate.target !== target || candidate.commit !== commit ||
      candidate.archive !== archiveName || candidate.sha256 !== sha256) {
    throw new Error(`Unexpected build metadata for ${archiveName}.`);
  }
  const checksum = fs.readFileSync(path.join(folder, `${archiveName}.sha256`), 'utf8').trim();
  if (checksum !== `${sha256}  ${archiveName}`) {
    throw new Error(`Checksum does not match ${archiveName}.`);
  }
  const verification = JSON.parse(fs.readFileSync(path.join(folder, `${archiveName}.linux.json`), 'utf8'));
  if (verification.artifact_sha256 !== sha256 || verification.product !== product ||
      verification.architecture !== architecture || verification.glibc_ceiling !== '2.35') {
    throw new Error(`Missing Linux compatibility evidence for ${archiveName}.`);
  }
  const bundle = `${archive}.sigstore.json`;
  const sign = run('cosign', [
    'sign-blob', '--key', key, '--bundle', bundle,
    '--use-signing-config=false', '--tlog-upload=false', archive,
  ], { env });
  if (!sign.ok) {
    const detail = sign.stderr?.trim().slice(0, 500);
    throw new Error(detail ? `Cosign sign-blob failed for ${archiveName}: ${detail}` : `Cosign sign-blob failed for ${archiveName}.`);
  }
  if (!fs.statSync(bundle, { throwIfNoEntry: false })?.isFile()) {
    throw new Error(`Missing signature bundle for ${archiveName}.`);
  }
  const verify = run('cosign', [
    'verify-blob', '--key', publicKey, '--bundle', bundle,
    '--insecure-ignore-tlog=true', archive,
  ], { env });
  if (!verify.ok) {
    fs.rmSync(bundle, { force: true });
    const detail = verify.stderr?.trim().slice(0, 500);
    throw new Error(detail ? `Cosign verify-blob failed for ${archiveName}: ${detail}` : `Cosign verify-blob failed for ${archiveName}.`);
  }
  if (await digest(archive) !== sha256) {
    fs.rmSync(bundle, { force: true });
    throw new Error(`${archiveName} changed during signing.`);
  }
  return { archive, bundle, sha256 };
}

if (process.argv[1] && path.resolve(process.argv[1]) === fileURLToPath(import.meta.url)) {
  const [, , directory, product, version, target, commit] = process.argv;
  if (!directory || !product || !version || !target || !commit) {
    console.error('Usage: node release/linux/sign.mjs <dir> <product> <version> <target> <commit>');
    process.exitCode = 1;
  } else {
    signLinuxCandidate(directory, product, version, target, commit)
      .then(({ archive, bundle }) => console.log(`Signed ${path.basename(archive)}: ${path.basename(bundle)}`))
      .catch(error => {
        console.error(error.message);
        process.exitCode = 1;
      });
  }
}
