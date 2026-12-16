import { execFileSync } from 'node:child_process';
import fs from 'node:fs';
import os from 'node:os';
import path from 'node:path';
import { fileURLToPath } from 'node:url';
import { configuredFingerprint, digest, verifyReleaseCode, waitForNotarization, withReleaseSigning } from './signing.mjs';

function command(program, args, options) {
  return execFileSync(program, args, { encoding: 'utf8', timeout: 120_000,
    stdio: [options?.input === undefined ? 'ignore' : 'pipe', 'pipe', 'pipe'], ...options });
}

const TARGET_ARCH = {
  'aarch64-apple-darwin': 'arm64',
  'x86_64-apple-darwin': 'x86_64',
};

async function candidateAt(directory, product, version, target, commit, { platform = process.platform, arch = process.arch, allowCrossHost = false } = {}) {
  const architecture = TARGET_ARCH[target];
  const hostSupportsTarget = allowCrossHost || (platform === 'darwin' && (arch === 'arm64' || (arch === 'x64' && target === 'x86_64-apple-darwin')));
  if (!architecture || !hostSupportsTarget || !/^[a-z][a-z0-9-]*$/.test(product) ||
      !/^[0-9][0-9a-zA-Z.+-]*$/.test(version) || !/^[a-f0-9]{40}$/.test(commit)) {
    throw new Error('Expected a native macOS candidate and its release product, version, target and source SHA.');
  }
  directory = path.resolve(directory);
  const name = `${product}-${version}-${target}`;
  const archive = `${name}.tar.gz`;
  const original = path.join(directory, archive);
  const candidateFile = path.join(directory, 'candidate.json');
  const candidate = JSON.parse(fs.readFileSync(candidateFile, 'utf8'));
  const checksum = `${archive}.sha256`;
  if (candidate.version !== version || candidate.target !== target || candidate.commit !== commit ||
      candidate.archive !== archive || candidate.sha256 !== await digest(original) ||
      fs.readFileSync(path.join(directory, checksum), 'utf8').trim() !== `${candidate.sha256}  ${archive}`) {
    throw new Error('The build candidate does not match the release input.');
  }
  const binaryPath = product === 'testrun' ? `bin/${product}` : product;
  return { name, archive, original, checksum, candidate, binaryPath, architecture };
}

/**
 * The executables BUILD.json records, as [path in the package, SHA-256]: the
 * product's own in `binary_sha256` and any shipped beside it, by file name,
 * in `additional_binaries`.
 */
function recordedBinaries(manifest, binaryPath) {
  const additional = Object.entries(manifest.additional_binaries ?? {});
  if (additional.some(([name]) => !/^[A-Za-z0-9][\w.-]*$/.test(name) || name === binaryPath)) {
    throw new Error('The build record names an invalid additional executable.');
  }
  return [[binaryPath, manifest.binary_sha256], ...additional];
}

export async function signArchive(directory, output, product, version, target, commit, options = {}) {
  const { run = command, verify = verifyReleaseCode, signing = withReleaseSigning, waitForAcceptance = true } = options;
  const { name, archive, original, checksum, candidate, binaryPath, architecture } =
    await candidateAt(directory, product, version, target, commit, options);
  const working = fs.mkdtempSync(path.join(path.dirname(path.resolve(output)), '.macos-candidate-'));
  try {
    const packaged = path.join(working, archive);
    const extracted = path.join(working, 'verified');
    const { fingerprint, notarizationId, sha256 } = await signing(async signer => {
      const stage = path.join(working, name);
      run('/usr/bin/tar', ['-xzf', original, '-C', working, name]);
      if (!fs.lstatSync(stage).isDirectory()) throw new Error('Expected the staged release directory.');
      const entries = fs.readdirSync(stage, { recursive: true, withFileTypes: true });
      if (entries.some(entry => !entry.isDirectory() && !entry.isFile())) {
        throw new Error('The staged archive contains unsupported file types.');
      }
      const manifestPath = path.join(stage, 'BUILD.json');
      const manifest = JSON.parse(fs.readFileSync(manifestPath, 'utf8'));
      const binaries = recordedBinaries(manifest, binaryPath);
      for (const [file, sha256] of binaries) {
        const binary = path.join(stage, file);
        if (!fs.lstatSync(binary).isFile() || sha256 !== await digest(binary) ||
            run('/usr/bin/lipo', ['-archs', binary]).trim() !== architecture) {
          throw new Error(`The staged executable ${file} does not match its build record or architecture.`);
        }
      }
      const { fingerprint } = signer;
      await signer.withKeychain(sign => {
        for (const [file] of binaries) sign(path.join(stage, file));
      });
      manifest.binary_sha256 = await digest(path.join(stage, binaryPath));
      for (const file of Object.keys(manifest.additional_binaries ?? {})) {
        manifest.additional_binaries[file] = await digest(path.join(stage, file));
      }
      fs.writeFileSync(manifestPath, JSON.stringify(manifest, null, 2) + '\n');
      const notarizationId = waitForAcceptance ? await signer.notarize(stage) : await signer.submitNotarization(stage);
      // Match the native builders' portable owner, mode and timestamp metadata.
      for (const file of [stage, ...entries.map(entry => path.join(entry.parentPath, entry.name))]) {
        const info = fs.statSync(file);
        fs.chmodSync(file, info.isDirectory() || (info.mode & 0o111) ? 0o755 : 0o644);
        fs.utimesSync(file, 0, 0);
      }
      run('/usr/bin/tar', ['--no-mac-metadata', '--format', 'gnutar', '--uid', '0', '--gid', '0', '--numeric-owner',
        '-czf', packaged, '-C', working, name]);
      fs.mkdirSync(extracted);
      run('/usr/bin/tar', ['-xzf', packaged, '-C', extracted, name]);
      for (const [file, sha256] of recordedBinaries(manifest, binaryPath)) {
        const binary = path.join(extracted, name, file);
        if (await digest(binary) !== sha256) throw new Error(`The archive changed the signed executable ${file}.`);
        verify(binary, fingerprint);
      }
      return { fingerprint, notarizationId, sha256: await digest(packaged) };
    });
    fs.writeFileSync(path.join(working, checksum), `${sha256}  ${archive}\n`);
    fs.writeFileSync(path.join(working, 'candidate.json'), JSON.stringify({ ...candidate, sha256 }) + '\n');
    const evidence = waitForAcceptance
      ? { fingerprint, notarizationId, sha256 }
      : { fingerprint, notarizationId, sha256, status: 'Submitted' };
    fs.writeFileSync(path.join(working, 'macos-signing.json'), JSON.stringify(evidence) + '\n');
    const files = path.join(working, 'release-output');
    fs.mkdirSync(files);
    for (const file of [archive, checksum, 'candidate.json', 'macos-signing.json']) fs.renameSync(path.join(working, file), path.join(files, file));
    if (fs.existsSync(output)) throw new Error('The signed release output already exists.');
    fs.renameSync(files, output);
  } finally {
    fs.rmSync(working, { recursive: true, force: true });
  }
}

async function checkFinalFiles(directory, files) {
  const found = fs.readdirSync(directory);
  if (found.length !== files.length || files.some(file => !found.includes(file) || !fs.lstatSync(path.join(directory, file)).isFile())) {
    throw new Error('Unexpected files in the signed release output.');
  }
  return Promise.all(files.map(file => digest(path.join(directory, file))));
}

export async function smokeArchive(directory, product, version, target, commit, options = {}) {
  const { run = command, probe, fingerprint = process.env.CANONIC_MACOS_SIGNING_FINGERPRINT } = options;
  const { name, archive, original, checksum, candidate, binaryPath } =
    await candidateAt(directory, product, version, target, commit, options);
  const files = [archive, checksum, 'candidate.json', 'macos-signing.json'];
  const hashes = await checkFinalFiles(directory, files);
  const evidence = JSON.parse(fs.readFileSync(path.join(directory, 'macos-signing.json'), 'utf8'));
  if (evidence.fingerprint !== configuredFingerprint(fingerprint ?? '') || evidence.sha256 !== candidate.sha256 || hashes[0] !== candidate.sha256) {
    throw new Error('The signed output does not match its signing evidence.');
  }
  const working = fs.mkdtempSync(path.join(os.tmpdir(), 'canonic-release-smoke-'));
  try {
    run('/usr/bin/tar', ['-xzf', original, '-C', working, name]);
    const binary = path.join(working, name, binaryPath);
    const env = product === 'testrun' ? { HOME: working, PATH: '/usr/bin:/bin' } : process.env;
    const smoke = (args, extras) => run(binary, args, { cwd: working, env, ...extras });
    if (smoke(['--version']).trim() !== `${product} ${version}`) {
      throw new Error('The signed executable did not report the candidate version.');
    }
    if (product === 'testrun') {
      const data = path.join(working, 'testrun-data');
      fs.mkdirSync(data);
      const report = JSON.parse(smoke(['--json', 'mcp', 'serve', '--check'],
        { env: { ...env, TESTRUN_DATA_ROOT: data } }));
      if (report.ok !== true || report.server !== 'canonic-testrun') {
        throw new Error('The signed executable did not report the Testrun MCP catalog.');
      }
    } else if (product === 'shield') {
      const input = JSON.stringify({ jsonrpc: '2.0', id: 1, method: 'initialize', params: {
        protocolVersion: '2025-06-18', capabilities: {}, clientInfo: { name: 'release-smoke', version: '1' },
      } }) + '\n';
      const replies = smoke(['mcp', 'serve', '--skills-only'], { input }).split('\n')
        .filter(line => line.trim()).map(line => JSON.parse(line));
      if (!replies.some(reply => reply.id === 1 && typeof reply.result?.serverInfo?.name === 'string' && reply.result.serverInfo.name)) {
        throw new Error('The signed executable did not initialize its MCP server.');
      }
    } else if (probe === 'catalog') {
      const report = JSON.parse(smoke(['mcp', 'serve', '--check']));
      if (report.ok !== true || report.server?.name !== product || report.server.version !== version ||
          !Array.isArray(report.tools) || !report.tools.includes('status')) {
        throw new Error('The signed executable did not report its MCP catalog.');
      }
    }
    const finalHashes = await checkFinalFiles(directory, files);
    if (hashes.some((hash, index) => hash !== finalHashes[index])) throw new Error('The signed candidate changed during the smoke check.');
  } finally {
    fs.rmSync(working, { recursive: true, force: true });
  }
}

export async function finalizeNotarization(directories, product, version, commit, options = {}) {
  const { env = process.env, wait = waitForNotarization, fingerprint = env.CANONIC_MACOS_SIGNING_FINGERPRINT } = options;
  const expectedFingerprint = configuredFingerprint(fingerprint ?? '');
  if (!Array.isArray(directories) || directories.length === 0) {
    throw new Error('Expected one or more signed macOS candidate directories.');
  }
  const entries = [];
  for (const directory of directories) {
    const candidate = JSON.parse(fs.readFileSync(path.join(directory, 'candidate.json'), 'utf8'));
    const info = await candidateAt(directory, product, version, candidate.target, commit, { allowCrossHost: true });
    const evidencePath = path.join(directory, 'macos-signing.json');
    const evidence = JSON.parse(fs.readFileSync(evidencePath, 'utf8'));
    if (evidence.fingerprint !== expectedFingerprint || evidence.sha256 !== info.candidate.sha256 ||
        typeof evidence.notarizationId !== 'string') {
      throw new Error(`The signed output for ${candidate.target} does not match its signing evidence.`);
    }
    entries.push({ evidencePath, fingerprint: expectedFingerprint, notarizationId: evidence.notarizationId, sha256: evidence.sha256 });
  }
  await wait(entries.map(entry => entry.notarizationId), options);
  for (const { evidencePath, fingerprint: fp, notarizationId, sha256 } of entries) {
    fs.writeFileSync(evidencePath, JSON.stringify({ fingerprint: fp, notarizationId, sha256 }) + '\n');
  }
}

if (process.argv[1] && path.resolve(process.argv[1]) === fileURLToPath(import.meta.url)) {
  const [, , operation, ...rest] = process.argv;
  let run;
  if ((operation === 'sign' || operation === 'sign-async') && rest.length === 6) {
    const [directory, product, version, target, commit, output] = rest;
    run = signArchive(directory, output, product, version, target, commit, { waitForAcceptance: operation === 'sign' });
  } else if (operation === 'smoke' && (rest.length === 5 || rest.length === 6)) {
    const [directory, product, version, target, commit, probe] = rest;
    run = smokeArchive(directory, product, version, target, commit, { probe });
  } else if (operation === 'wait-notarization' && rest.length >= 4) {
    const [product, version, commit, ...directories] = rest;
    run = finalizeNotarization(directories, product, version, commit);
  } else {
    run = Promise.reject(new Error('Expected sign, sign-async, smoke, or wait-notarization.'));
  }
  run.catch(error => {
    console.error(error.message);
    process.exitCode = 1;
  });
}
