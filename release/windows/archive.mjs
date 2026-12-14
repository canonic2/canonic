// Signs the executables inside a Windows release candidate and rebuilds its
// archive, build record, checksum and candidate record around them.

import { spawnSync } from 'node:child_process';
import fs from 'node:fs';
import os from 'node:os';
import path from 'node:path';
import { fileURLToPath } from 'node:url';

import { digest, verifyTarget } from '../../tools/release/candidate.mjs';
import { configuredPublisher, signFiles, verifySigned } from './signing.mjs';
import { extractZip, filesBelow, windowsPackageRoot, writeZip } from './zip.mjs';

const MACHINES = { 'x86_64-pc-windows-msvc': 0x8664, 'aarch64-pc-windows-msvc': 0xaa64 };

/** The processor a Windows executable is built for, or null for other files. */
export function machine(file) {
  const bytes = fs.readFileSync(file);
  if (bytes.length < 0x40 || bytes.toString('latin1', 0, 2) !== 'MZ') return null;
  const header = bytes.readUInt32LE(0x3c);
  if (header + 6 > bytes.length || bytes.toString('latin1', header, header + 4) !== 'PE\0\0') return null;
  return bytes.readUInt16LE(header + 4);
}

function packageRoot({ product, version, target, commit }) {
  if (!MACHINES[target] || !/^[a-z][a-z0-9-]*$/.test(product) || !/^[0-9][0-9a-zA-Z.+-]*$/.test(version) || !/^[a-f0-9]{40}$/.test(commit)) {
    throw new Error('Expected a Windows release candidate target and its product, version and source SHA.');
  }
  return windowsPackageRoot(product, version, target);
}

/**
 * Extracts a release ZIP into the new folder `destination` and checks that
 * BUILD.json records every executable in it, with its digest, for `target`.
 * The product's own executable is the first of the returned `binaries`.
 */
async function openPackage(archive, destination, release) {
  const name = packageRoot(release);
  extractZip(archive, destination);
  if (name && fs.readdirSync(destination).join() !== name) throw new Error(`Expected one ${name} folder in ${path.basename(archive)}.`);
  const folder = path.join(destination, name);
  const manifest = JSON.parse(fs.readFileSync(path.join(folder, 'BUILD.json'), 'utf8'));
  const binary = release.product === 'testrun' ? 'bin/testrun.exe' : `${release.product}.exe`;
  const additional = manifest.additional_binaries ?? {};
  if (Object.keys(additional).some(file => !/^[A-Za-z0-9][\w.-]*\.exe$/.test(file) || file === binary)) {
    throw new Error('The build record names an invalid additional executable.');
  }
  const recorded = { ...additional, [binary]: manifest.binary_sha256 };
  for (const [file, sha256] of Object.entries(recorded)) {
    const executable = path.join(folder, file);
    if (!fs.lstatSync(executable, { throwIfNoEntry: false })?.isFile() || await digest(executable) !== sha256 ||
        machine(executable) !== MACHINES[release.target]) {
      throw new Error(`The executable ${file} does not match its build record or architecture.`);
    }
  }
  const unrecorded = filesBelow(folder).find(file => !Object.hasOwn(recorded, file) && machine(path.join(folder, file)) !== null);
  if (unrecorded) throw new Error(`The build record does not name the executable ${unrecorded}.`);
  const binaries = [binary, ...Object.keys(additional)].map(file => path.join(folder, file));
  return { folder, manifest, binaries };
}

/** Signs the candidate in `directory` and writes the signed one to the new folder `output`. */
export async function signWindowsArchive(directory, output, release, { sign = signFiles, verify = verifySigned } = {}) {
  const name = packageRoot(release);
  output = path.resolve(output);
  if (fs.existsSync(output)) throw new Error('The signed release output already exists.');
  const { file: original } = await verifyTarget(directory, { ...release, name: release.product });
  const candidate = JSON.parse(fs.readFileSync(path.join(directory, 'candidate.json'), 'utf8'));
  const archive = path.basename(original);
  fs.mkdirSync(path.dirname(output), { recursive: true });
  const working = fs.mkdtempSync(path.join(path.dirname(output), '.windows-candidate-'));
  try {
    const { folder, manifest, binaries } = await openPackage(original, path.join(working, 'input'), release);
    const { publisherId } = await sign(binaries);
    const [binary, ...additional] = binaries;
    manifest.binary_sha256 = await digest(binary);
    for (const file of additional) manifest.additional_binaries[path.basename(file)] = await digest(file);
    fs.writeFileSync(path.join(folder, 'BUILD.json'), JSON.stringify(manifest, null, 2) + '\n');

    const files = path.join(working, 'release-output');
    fs.mkdirSync(files);
    const packaged = path.join(files, archive);
    writeZip(folder, name, packaged);
    const final = await openPackage(packaged, path.join(working, 'verified'), release);
    for (const executable of final.binaries) verify(executable, publisherId);

    const sha256 = await digest(packaged);
    fs.writeFileSync(`${packaged}.sha256`, `${sha256}  ${archive}\n`);
    fs.writeFileSync(path.join(files, 'candidate.json'), JSON.stringify({ ...candidate, sha256 }) + '\n');
    fs.writeFileSync(path.join(files, 'windows-signing.json'), JSON.stringify({ publisherId, sha256 }) + '\n');
    fs.renameSync(files, output);
  } finally {
    fs.rmSync(working, { recursive: true, force: true });
  }
}

function reportedVersion(executable) {
  const result = spawnSync(executable, ['--version'], { encoding: 'utf8', timeout: 60_000, stdio: ['ignore', 'pipe', 'pipe'] });
  if (result.error || result.status !== 0) throw new Error(`${path.basename(executable)} --version failed: ${result.error?.message ?? result.stderr}`);
  return result.stdout.trim();
}

/** Checks the signed candidate in `directory` on a host of its architecture and runs it. */
export async function smokeWindowsArchive(directory, release, {
  publisherId = process.env.CANONIC_WINDOWS_SIGNING_PUBLISHER_ID, verify = verifySigned, report = reportedVersion,
} = {}) {
  const trusted = configuredPublisher(publisherId ?? '');
  packageRoot(release);
  const { file, sha256 } = await verifyTarget(directory, { ...release, name: release.product });
  const evidence = JSON.parse(fs.readFileSync(path.join(directory, 'windows-signing.json'), 'utf8'));
  if (evidence.publisherId !== trusted || evidence.sha256 !== sha256) {
    throw new Error('The Windows signing record does not match the archive and the trusted certificate profile.');
  }
  const working = fs.mkdtempSync(path.join(os.tmpdir(), 'canonic-windows-smoke-'));
  try {
    const { binaries } = await openPackage(file, path.join(working, 'package'), release);
    for (const executable of binaries) verify(executable, trusted);
    const version = report(binaries[0]);
    if (!version.split(/\s+/).includes(release.version)) {
      throw new Error(`The signed executable reports "${version}", not ${release.version}.`);
    }
  } finally {
    fs.rmSync(working, { recursive: true, force: true });
  }
}

async function main([operation, directory, product, version, target, commit, output, ...rest]) {
  const release = { product, version, target, commit };
  if (operation === 'sign' && output && !rest.length) {
    await signWindowsArchive(directory, output, release);
  } else if (operation === 'smoke' && commit && !output) {
    await smokeWindowsArchive(directory, release);
  } else {
    throw new Error('Usage: node release/windows/archive.mjs sign INPUT PRODUCT VERSION TARGET COMMIT OUTPUT | smoke FOLDER PRODUCT VERSION TARGET COMMIT');
  }
}

if (process.argv[1] && path.resolve(process.argv[1]) === fileURLToPath(import.meta.url)) {
  main(process.argv.slice(2)).catch(error => {
    console.error(error.message);
    process.exitCode = 1;
  });
}
