// Installs this host's target from a downloaded release candidate: the
// signed bytes the release will publish, verified against trusted keys this
// machine holds, never a local rebuild.

import { execFileSync, spawnSync } from 'node:child_process';
import fs from 'node:fs';
import os from 'node:os';
import path from 'node:path';
import { parseEnv } from 'node:util';

import { SETTINGS, configuredPublisher, verifySigned } from '../../release/windows/signing.mjs';
import { extractZip, windowsPackageRoot } from '../../release/windows/zip.mjs';
import { readState, verifyTarget, workDirectory } from './candidate.mjs';
import { verifyRelease } from './manifest.mjs';
import { checkMcpServer } from './mcp.mjs';
import { afterInstallCommands, hostTarget } from './product.mjs';

/** Trusted signing settings from the environment or the root's ignored .env. */
export function trust(root, env = process.env) {
  let config = {};
  try {
    config = parseEnv(fs.readFileSync(path.join(root, '.env'), 'utf8'));
  } catch (error) {
    if (error.code !== 'ENOENT') throw new Error('Cannot read the ignored root .env.');
  }
  const value = name => env[name]?.trim() || config[name]?.trim() || '';
  return {
    fingerprint: value('CANONIC_MACOS_SIGNING_FINGERPRINT').toUpperCase(),
    releaseKey: value('CANONIC_RELEASE_ML_DSA_PUBLIC_KEY'),
    publicKey: value('CANONIC_LINUX_SIGNING_PUBLIC_KEY'),
    publisherId: value(SETTINGS.publisherId),
  };
}

function run(program, args, what) {
  const result = spawnSync(program, args, { encoding: 'utf8', stdio: ['ignore', 'pipe', 'pipe'] });
  if (result.error || result.status !== 0) {
    const detail = (result.error?.message ?? result.stderr ?? '').trim().slice(0, 500);
    throw new Error(`${what} failed${detail ? `: ${detail}` : ''}`);
  }
  return result.stdout;
}

/** Entries of an archive, refusing any that would land outside `top`. */
export function checkEntries(listing, top) {
  const entries = listing.split('\n').map(line => line.replace(/\r$/, '')).filter(Boolean);
  for (const entry of entries) {
    const parts = entry.replace(/\/$/, '').split('/');
    if (entry.startsWith('/') || parts[0] !== top || parts.includes('..') || parts.includes('')) {
      throw new Error(`The archive entry ${entry} is outside ${top}/.`);
    }
  }
  if (!entries.length) throw new Error('The archive is empty.');
  return entries;
}

function verifySignature({ platform, folder, archive, sha256, executables, trusted, verifyWindows }) {
  if (platform === 'win32') {
    const publisherId = configuredPublisher(trusted.publisherId);
    const evidence = JSON.parse(fs.readFileSync(path.join(folder, 'windows-signing.json'), 'utf8'));
    if (evidence.publisherId !== publisherId || evidence.sha256 !== sha256) {
      throw new Error(`The Windows signing record does not match ${path.basename(archive)} and the trusted certificate profile.`);
    }
    for (const executable of executables) verifyWindows(executable, publisherId);
    return;
  }
  if (platform === 'darwin') {
    if (!/^[A-F0-9]{40}$/.test(trusted.fingerprint)) {
      throw new Error('Set CANONIC_MACOS_SIGNING_FINGERPRINT in .env to the trusted Developer ID certificate fingerprint.');
    }
    const evidence = JSON.parse(fs.readFileSync(path.join(folder, 'macos-signing.json'), 'utf8'));
    if (String(evidence.fingerprint).toUpperCase() !== trusted.fingerprint || evidence.sha256 !== sha256 ||
        !/^[a-f0-9]{8}(-[a-f0-9]{4}){3}-[a-f0-9]{12}$/.test(evidence.notarizationId ?? '')) {
      throw new Error(`The macOS signing record does not match ${path.basename(archive)} and the trusted certificate.`);
    }
    run('/usr/bin/codesign', [
      '--verify', '--strict', '-R',
      `=anchor apple generic and certificate leaf[field.1.2.840.113635.100.6.1.13] exists and certificate leaf = H"${trusted.fingerprint}"`,
      ...executables,
    ], 'Developer ID signature verification');
    return;
  }
  if (!trusted.publicKey || !path.isAbsolute(trusted.publicKey) || !fs.statSync(trusted.publicKey, { throwIfNoEntry: false })?.isFile()) {
    throw new Error('Set CANONIC_LINUX_SIGNING_PUBLIC_KEY in .env to the absolute path of the trusted Linux release public key.');
  }
  run('cosign', [
    'verify-blob', '--key', trusted.publicKey, '--bundle', `${archive}.sigstore.json`,
    '--insecure-ignore-tlog=true', archive,
  ], 'Cosign signature verification');
}

/** Replaces `destination` with `source`, keeping the old copy in `trash` until it succeeds. */
function replace(source, destination, trash) {
  fs.mkdirSync(path.dirname(destination), { recursive: true });
  const old = fs.existsSync(destination);
  if (old) fs.renameSync(destination, trash);
  try {
    fs.renameSync(source, destination);
  } catch (error) {
    if (old) fs.renameSync(trash, destination);
    throw error;
  }
}

/**
 * Installs `version` of `product` from its downloaded candidate into
 * PREFIX/bin, PREFIX/share for its resources, then lets the installed
 * executable register itself. Of the product's optional executables it
 * installs those named in `extras` and updates those already in PREFIX/bin,
 * so executables that work together never differ in version.
 */
export async function installCandidate({
  product, version, root, extras = [], prefix = path.join(os.homedir(), '.local'),
  platform = process.platform, arch = process.arch, env = process.env, log = console.log,
  verifyWindows = verifySigned,
}) {
  const unknown = extras.find(file => !product.optional.includes(file));
  if (unknown !== undefined) {
    throw new Error(`${product.title} has no optional executable ${unknown}${product.optional.length ? `; it has ${product.optional.join(', ')}` : ''}.`);
  }
  const target = hostTarget(platform, arch);
  const work = workDirectory(product, version);
  const state = readState(work);
  if (!state) {
    throw new Error(`No ${product.title} ${version} candidate in ${work}. Run: node tools/release/cli.mjs candidate ${path.relative(root, product.dir)} ${version}`);
  }
  const folder = path.join(work, 'artifacts', `${product.name}-${target}`);
  const { file: archive, sha256 } = await verifyTarget(folder, { name: product.name, version, target, commit: state.commit });
  const trusted = trust(root, env);
  if (!trusted.releaseKey) throw new Error('Set CANONIC_RELEASE_ML_DSA_PUBLIC_KEY to the reviewed release public key.');
  verifyRelease({ product: product.name, version, target, file: archive, sha256 }, trusted.releaseKey);
  const windows = platform === 'win32';
  const top = windows ? windowsPackageRoot(product.name, version, target) : `${product.name}-${version}-${target}`;
  if (!windows) checkEntries(run('tar', ['-tzf', archive], `Listing ${path.basename(archive)}`), top);
  const executableName = file => windows ? `${file}.exe` : file;

  const bin = path.join(prefix, 'bin');
  fs.mkdirSync(bin, { recursive: true });
  const stage = fs.mkdtempSync(path.join(bin, '.canonic-install-'));
  try {
    const extracted = path.join(stage, 'package');
    if (windows) {
      extractZip(archive, extracted);
      if (top && fs.readdirSync(extracted).join() !== top) throw new Error(`${path.basename(archive)} holds more than ${top}/.`);
    } else {
      fs.mkdirSync(extracted);
      run('tar', ['-xzf', archive, '-C', extracted, '--no-same-owner'], `Extracting ${path.basename(archive)}`);
    }
    const staged = path.join(extracted, top, executableName(product.binary));
    const companions = product.optional
      .filter(file => extras.includes(file) || fs.existsSync(path.join(bin, executableName(file))))
      .map(file => path.join(path.dirname(staged), executableName(file)));
    const executables = [staged, ...companions];
    for (const executable of executables) {
      if (!fs.lstatSync(executable, { throwIfNoEntry: false })?.isFile()) {
        throw new Error(`${path.basename(archive)} has no ${path.relative(path.join(extracted, top), executable)}.`);
      }
    }
    verifySignature({ platform, folder, archive, sha256, executables, trusted, verifyWindows });
    const reported = run(staged, ['--version'], `${product.binary} --version`);
    if (!reported.split(/\s+/).includes(version)) {
      throw new Error(`The candidate reports "${reported.trim()}", not ${version}.`);
    }
    if (product.mcpServer) {
      const server = await checkMcpServer(staged, product.mcpServer);
      if (server.version !== version) {
        throw new Error(`The candidate's MCP server reports ${server.name} ${server.version}, not ${version}.`);
      }
      log(`The candidate's MCP server answered initialize as ${server.name} ${server.version}.`);
    }
    if (product.share) {
      replace(path.join(extracted, top, product.share), path.join(prefix, product.share), path.join(stage, 'previous-share'));
    }
    const installed = path.join(bin, path.basename(staged));
    for (const executable of executables) {
      const name = path.basename(executable);
      // Elsewhere one rename swaps the executable. Windows can move a running
      // one aside but not overwrite it.
      if (windows) replace(executable, path.join(bin, name), path.join(stage, `previous-${name}`));
      else fs.renameSync(executable, path.join(bin, name));
    }
    for (const [program, ...args] of afterInstallCommands(product, installed, platform)) {
      execFileSync(program, args, { stdio: 'inherit' });
    }
    const beside = companions.length ? ` with ${companions.map(file => path.basename(file)).join(', ')}` : '';
    log(`Installed ${product.title} ${version} (${target}) from candidate run ${state.run} at ${installed}${beside}.`);
    return { installed, target, run: state.run, commit: state.commit };
  } finally {
    try {
      fs.rmSync(stage, { recursive: true, force: true });
    } catch (error) {
      // A replaced executable that is still running cannot be deleted yet.
      if (!windows) throw error;
      log(`Delete ${stage} after closing the previous ${product.title}.`);
    }
  }
}
