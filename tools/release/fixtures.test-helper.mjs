// Test fixtures: a temporary repository root with example packages, and a
// fake GitHub that serves one candidate run whose artifacts are real archives
// of a small executable.

import { execFileSync } from 'node:child_process';
import { createHash } from 'node:crypto';
import fs from 'node:fs';
import os from 'node:os';
import path from 'node:path';

import { writeZip } from '../../release/windows/zip.mjs';
import { archiveName, loadProduct } from './product.mjs';

export const VERSION = '1.2.3';
export const COMMIT = 'b'.repeat(40);
export const RUN = 4242;
export const REPOSITORY = 'example/acme';

/** An MCP server's reply to the release check's `initialize` request. */
export const initializeReply = (name, version) => JSON.stringify({
  jsonrpc: '2.0', id: 1, result: { protocolVersion: '2025-06-18', capabilities: {}, serverInfo: { name, version } },
});

/** Example release.json files: one plain binary, one with resources. */
export const CONFIGS = {
  acme: {
    repository: REPOSITORY,
    optional: ['acme-helper'],
    afterInstall: [{ run: ['{binary}', 'register', '{binary}'] }],
  },
  widget: {
    title: 'Widget',
    repository: REPOSITORY,
    binary: 'bin/widget',
    share: 'share/widget',
    afterInstall: [{ run: ['{binary}', 'publish-runner'], platforms: ['darwin'] }],
  },
};

export function temporary(t) {
  const root = fs.mkdtempSync(path.join(os.tmpdir(), 'canonic-release-'));
  t.after(() => fs.rmSync(root, { recursive: true, force: true }));
  return root;
}

/** Writes packages/NAME/release.json under `root` and loads that product. */
export function fixtureProduct(root, name, config = CONFIGS[name]) {
  const dir = path.join(root, 'packages', name);
  fs.mkdirSync(dir, { recursive: true });
  fs.writeFileSync(path.join(dir, 'release.json'), JSON.stringify(config));
  return loadProduct(root, name);
}

/** A successful candidate run as the Actions API reports it. */
export function candidateRun(product, overrides = {}) {
  return {
    id: RUN,
    path: `.github/workflows/${product.workflow}@refs/heads/main`,
    event: 'workflow_dispatch',
    head_branch: 'main',
    head_sha: COMMIT,
    head_repository: { full_name: product.repository },
    display_title: `${product.title} ${VERSION} • candidate`,
    status: 'completed',
    conclusion: 'success',
    html_url: `https://github.com/${product.repository}/actions/runs/${RUN}`,
    ...overrides,
  };
}

/** A product CI run on main as the Actions API reports it. */
export function ciRun(product, overrides = {}) {
  return {
    id: 77,
    event: 'workflow_dispatch',
    head_sha: COMMIT,
    status: 'completed',
    conclusion: 'success',
    html_url: `https://github.com/${product.repository}/actions/runs/77`,
    ...overrides,
  };
}

/**
 * Writes the artifact folder for `target`, its archive holding an executable
 * at `product.binary` that records each call in `calls`, runs the shell line
 * `serve` and prints VERSION.
 */
export function writeTarget(directory, product, target, { calls, extra = {}, serve = '' } = {}) {
  const folder = path.join(directory, `${product.name}-${target}`);
  const archive = archiveName(product.name, VERSION, target);
  const windows = target.endsWith('-msvc');
  const top = `${product.name}-${VERSION}-${target}`;
  const build = fs.mkdtempSync(path.join(os.tmpdir(), 'canonic-build-'));
  try {
    const executable = path.join(build, top, product.binary + (windows ? '.exe' : ''));
    fs.mkdirSync(path.dirname(executable), { recursive: true });
    const record = calls ? `echo "$@" >> '${calls}'\n` : '';
    fs.writeFileSync(executable, `#!/bin/sh\n${record}${serve}\necho "${product.name} ${VERSION}"\n`, { mode: 0o755 });
    for (const [file, text] of Object.entries(extra)) {
      fs.mkdirSync(path.dirname(path.join(build, top, file)), { recursive: true });
      fs.writeFileSync(path.join(build, top, file), text);
    }
    fs.mkdirSync(folder, { recursive: true });
    if (windows) writeZip(path.join(build, top), top, path.join(folder, archive));
    else execFileSync('tar', ['-czf', path.join(folder, archive), '-C', build, top]);
  } finally {
    fs.rmSync(build, { recursive: true, force: true });
  }
  const sha256 = createHash('sha256').update(fs.readFileSync(path.join(folder, archive))).digest('hex');
  fs.writeFileSync(path.join(folder, `${archive}.sha256`), `${sha256}  ${archive}\n`);
  fs.writeFileSync(path.join(folder, 'candidate.json'),
    JSON.stringify({ version: VERSION, target, commit: COMMIT, archive, sha256 }));
  fs.writeFileSync(`${path.join(folder, archive)}.sigstore.json`, '{}');
  return { folder, archive: path.join(folder, archive), sha256 };
}

/** An attestation of the candidate run over every file now beside `file`. */
export function attestation(product, file, certificate = {}) {
  const folder = path.dirname(file);
  const repository = `https://github.com/${product.repository}`;
  return {
    certificate: {
      buildConfigURI: `${repository}/.github/workflows/${product.workflow}@refs/heads/main`,
      runInvocationURI: `${repository}/actions/runs/${RUN}/attempts/1`,
      ...certificate,
    },
    subjects: fs.readdirSync(folder).map(name => ({
      name, digest: { sha256: createHash('sha256').update(fs.readFileSync(path.join(folder, name))).digest('hex') },
    })),
  };
}

/**
 * A fake of github.mjs serving `run` and recording what it was asked.
 * `compare` is the status of every compare, or a function of its route.
 * `ciRuns` are the product CI runs listed for any commit, by default one
 * passing push; `ci` is the CI run a dispatch or watch ends with.
 */
export function fakeGithub(product, {
  run = candidateRun(product), compare = 'ahead', artifacts, writeArtifacts,
  ciRuns = [ciRun(product, { event: 'push' })], ci = ciRun(product),
  attestations = file => [attestation(product, file)],
} = {}) {
  const calls = [];
  const inRepository = repository => {
    if (repository !== product.repository) throw new Error(`unexpected repository ${repository}`);
  };
  return {
    calls,
    api(route, repository) {
      inRepository(repository);
      calls.push(['api', route]);
      if (route === 'git/ref/heads/main') return { object: { sha: COMMIT } };
      if (route === `actions/runs/${run.id}`) return run;
      if (route.startsWith(`actions/workflows/${product.ci}/runs?`)) return { workflow_runs: ciRuns };
      if (route === `actions/runs/${ci.id}`) return ci;
      if (route.startsWith('compare/')) return { status: typeof compare === 'function' ? compare(route) : compare };
      if (route.startsWith(`actions/runs/${run.id}/artifacts`)) {
        return { artifacts: (artifacts ?? product.targets.map(target => `${product.name}-${target}`)).map(name => ({ name, expired: false })) };
      }
      if (route === `releases/tags/${product.name}/v${VERSION}`) {
        return { draft: false, prerelease: false, target_commitish: COMMIT, html_url: 'https://example.com/release' };
      }
      throw new Error(`unexpected route ${route}`);
    },
    dispatch(workflow, inputs, repository) {
      inRepository(repository);
      calls.push(['dispatch', workflow, inputs]);
      return workflow === product.ci ? ci.id : run.id;
    },
    watch(id, repository) {
      inRepository(repository);
      calls.push(['watch', id]);
      return id === ci.id ? ci : run;
    },
    attestations(file, repository) {
      inRepository(repository);
      calls.push(['attestations', path.basename(file)]);
      return attestations(file);
    },
    download(id, pattern, directory, repository) {
      inRepository(repository);
      calls.push(['download', id, pattern]);
      (writeArtifacts ?? (dir => product.targets.forEach(target => writeTarget(dir, product, target))))(directory);
    },
  };
}
