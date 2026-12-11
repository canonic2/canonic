// Release candidates: one build-only run of a product's release workflow,
// kept as GitHub Actions artifacts and downloaded locally under
// PACKAGE/dist/release/VERSION/ (run.json and artifacts/). Installing and
// publishing both use that same run, so the bytes tested on this machine are
// the bytes released.

import { createHash } from 'node:crypto';
import fs from 'node:fs';
import path from 'node:path';

import { archiveName } from './product.mjs';

const VERSION = /^(0|[1-9]\d*)\.(0|[1-9]\d*)\.(0|[1-9]\d*)$/;
const COMMIT = /^[a-f0-9]{40}$/;

export function checkVersion(version) {
  if (!VERSION.test(version ?? '')) throw new Error(`Expected a stable MAJOR.MINOR.PATCH version, not ${version}.`);
}

export function checkCommit(commit) {
  if (!COMMIT.test(commit ?? '')) throw new Error(`Expected a full 40-character commit SHA, not ${commit}.`);
}

export function checkRunId(id) {
  if (!/^[1-9]\d{0,19}$/.test(String(id ?? ''))) throw new Error(`Expected an Actions run ID, not ${id}.`);
  return Number(id);
}

export async function digest(file) {
  const hash = createHash('sha256');
  for await (const chunk of fs.createReadStream(file)) hash.update(chunk);
  return hash.digest('hex');
}

/**
 * The reason `run` is not a usable candidate for `version`, or null. A
 * candidate is a successful build-only dispatch of the product's release
 * workflow from main in the product's repository. The run's own commit is
 * the main tip it was dispatched from; it builds its `commit` input, which
 * may be older. With `finished: false`, a run still in progress passes.
 */
export function candidateProblem(run, { product, version, finished = true }) {
  const workflow = String(run?.path ?? '').split('@')[0];
  const titles = [`${product.title} ${version} • candidate`, `${product.title} ${version} • build-only`];
  if (workflow !== `.github/workflows/${product.workflow}` || run.event !== 'workflow_dispatch' ||
      run.head_branch !== 'main' || run.head_repository?.full_name !== product.repository) {
    return `Run ${run?.id} is not a ${product.workflow} dispatch from main in ${product.repository}.`;
  }
  if (!titles.includes(run.display_title)) {
    return `Run ${run.id} is "${run.display_title}", not a ${product.title} ${version} candidate.`;
  }
  if (finished && (run.status !== 'completed' || run.conclusion !== 'success')) {
    return `Run ${run.id} has not succeeded (${run.status}, ${run.conclusion ?? 'no conclusion'}).`;
  }
  return null;
}

/** The artifact names a complete candidate run uploads. */
export function candidateArtifacts(product) {
  return product.targets.map(target => `${product.name}-${target}`);
}

/**
 * Checks one downloaded target folder against its candidate record and
 * returns the archive path and digest.
 */
export async function verifyTarget(folder, { name, version, target, commit }) {
  const archive = archiveName(name, version, target);
  const file = path.join(folder, archive);
  const sha256 = await digest(file);
  const record = JSON.parse(fs.readFileSync(path.join(folder, 'candidate.json'), 'utf8'));
  if (record.version !== version || record.target !== target || record.commit !== commit ||
      record.archive !== archive || record.sha256 !== sha256) {
    throw new Error(`${archive} does not match its candidate record for ${version} at ${commit}.`);
  }
  const checksum = fs.readFileSync(path.join(folder, `${archive}.sha256`), 'utf8').trim();
  if (checksum !== `${sha256}  ${archive}`) throw new Error(`The checksum file does not match ${archive}.`);
  return { file, sha256 };
}

/**
 * The commit a new candidate builds, once the product's CI has passed on it.
 * CI runs on pull requests and before releases, not on pushes to main, so a
 * main commit without a passing push or dispatched run is tested here: a CI
 * run dispatched on main tests the tip it starts from, and that tip is what
 * the candidate builds. A named `commit` must already have passed, because a
 * dispatch cannot test an older commit.
 */
export function testedCommit({ product, commit, github, log = console.log }) {
  const repo = product.repository;
  const sha = commit ?? github.api('git/ref/heads/main', repo).object.sha;
  checkCommit(sha);
  const runs = (github.api(`actions/workflows/${product.ci}/runs?branch=main&head_sha=${sha}&per_page=100`, repo)
    .workflow_runs ?? []).filter(run => run.event === 'push' || run.event === 'workflow_dispatch');
  if (runs.some(run => run.conclusion === 'success')) return sha;
  let id = runs.find(run => run.status !== 'completed')?.id;
  if (id === undefined) {
    if (commit !== undefined) {
      throw new Error(`${product.ci} has not passed on ${commit}. Omit --commit to test and release the main tip.`);
    }
    id = github.dispatch(product.ci, {}, repo);
    log(`Dispatched ${product.ci} run ${id} on main.`);
  }
  log(`Waiting for ${product.ci} run ${id}`);
  try { github.watch(id, repo); } catch { /* The run's conclusion below decides. */ }
  const run = github.api(`actions/runs/${id}`, repo);
  if (run.status !== 'completed' || run.conclusion !== 'success') {
    throw new Error(`${product.ci} run ${id} did not pass. Fix it or rerun its failed jobs at ${run.html_url}, then run this again.`);
  }
  checkCommit(run.head_sha);
  return run.head_sha;
}

export function workDirectory(product, version) {
  return path.join(product.dir, 'dist', 'release', version);
}

export function readState(work) {
  const file = path.join(work, 'run.json');
  if (!fs.existsSync(file)) return null;
  const state = JSON.parse(fs.readFileSync(file, 'utf8'));
  checkCommit(state.commit);
  checkRunId(state.run);
  return state;
}

/**
 * Builds, or adopts, the candidate for `version` and downloads its
 * artifacts. A saved run is reused; `runId` adopts an existing run;
 * otherwise a new build-only run is dispatched from main for `commit`,
 * default the main tip, once product CI has passed on it (testedCommit).
 * A run builds the commit it was given, so commits that land on main after
 * it change nothing.
 */
export async function fetchCandidate({ product, version, runId, commit, github, log = console.log }) {
  checkVersion(version);
  if (commit !== undefined) checkCommit(commit);
  const repo = product.repository;
  const work = workDirectory(product, version);
  fs.mkdirSync(work, { recursive: true });
  const saved = readState(work);
  if (saved && runId !== undefined && saved.run !== runId) {
    throw new Error(`${path.join(work, 'run.json')} records run ${saved.run}. Move ${work} aside to use run ${runId}.`);
  }
  if (saved && commit !== undefined && saved.commit !== commit) {
    throw new Error(`${path.join(work, 'run.json')} records commit ${saved.commit}. Move ${work} aside to build ${commit}.`);
  }
  let id = saved?.run ?? runId;
  let built = saved?.commit ?? commit;
  const dispatching = id === undefined;
  if (dispatching) {
    built = testedCommit({ product, commit: built, github, log });
    id = github.dispatch(product.workflow, { version, commit: built }, repo);
    log(`Dispatched ${product.title} ${version} candidate run ${id} for ${built}.`);
  }
  let run = github.api(`actions/runs/${id}`, repo);
  // An adopted run without --commit is taken to build its own main tip.
  built ??= run.head_sha;
  if (!saved) {
    // run.json pins this folder to one run, so only a candidate of this
    // product and version may be saved; a mistyped --run must not stick.
    // A run this call just dispatched is ours, and GitHub names it only
    // after it starts, so its name is checked once it finishes.
    const problem = !dispatching && candidateProblem(run, { product, version, finished: false });
    if (problem) throw new Error(problem);
    fs.writeFileSync(path.join(work, 'run.json'), `${JSON.stringify({ commit: built, run: id })}\n`, { flag: 'wx' });
  }
  if (run.status !== 'completed') {
    log(`Waiting for ${run.html_url}`);
    try { github.watch(id, repo); } catch { /* The run's conclusion below decides. */ }
    run = github.api(`actions/runs/${id}`, repo);
  }
  const problem = candidateProblem(run, { product, version });
  if (problem) throw new Error(`${problem} Inspect ${run.html_url}; rerun failed jobs there, then run this again.`);
  const artifacts = path.join(work, 'artifacts');
  if (!fs.existsSync(artifacts)) {
    const download = fs.mkdtempSync(path.join(work, 'download-'));
    github.download(id, `${product.name}-*`, download, repo);
    fs.renameSync(download, artifacts);
  }
  const found = fs.readdirSync(artifacts).sort();
  const wanted = candidateArtifacts(product).sort();
  if (found.join('\n') !== wanted.join('\n')) {
    throw new Error(`${artifacts} should hold exactly ${wanted.join(', ')}.`);
  }
  for (const target of product.targets) {
    await verifyTarget(path.join(artifacts, `${product.name}-${target}`), { name: product.name, version, target, commit: built });
  }
  log(`${product.title} ${version} candidate: run ${id} at ${built}, ${product.targets.length} targets verified in ${artifacts}.`);
  return { work, artifacts, run: id, commit: built };
}

/**
 * Confirms in the publishing workflow that `runId` is a candidate of
 * `version` dispatched from a main that contains `commit`, that `commit` is
 * on main at `head`, and that every target artifact is still available. The
 * publish job then checks each artifact's record names `commit`.
 */
export function admitCandidate({ product, version, commit, runId, head, github }) {
  checkVersion(version);
  checkCommit(commit);
  checkCommit(head);
  const repo = product.repository;
  const run = github.api(`actions/runs/${runId}`, repo);
  const problem = candidateProblem(run, { product, version });
  if (problem) throw new Error(problem);
  const contains = (tip, what) => {
    if (!['ahead', 'identical'].includes(github.api(`compare/${commit}...${tip}`, repo).status)) {
      throw new Error(`Candidate commit ${commit} is not on ${what}.`);
    }
  };
  contains(run.head_sha, `main at ${run.head_sha}, which run ${runId} was dispatched from`);
  contains(head, `main at ${head}`);
  const listed = github.api(`actions/runs/${runId}/artifacts?per_page=100`, repo).artifacts ?? [];
  const missing = candidateArtifacts(product).filter(name =>
    !listed.some(artifact => artifact.name === name && !artifact.expired));
  if (missing.length) {
    throw new Error(`Run ${runId} no longer has ${missing.join(', ')}. Build a new candidate.`);
  }
  return run;
}
