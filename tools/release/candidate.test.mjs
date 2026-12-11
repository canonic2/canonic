import assert from 'node:assert/strict';
import fs from 'node:fs';
import path from 'node:path';
import test from 'node:test';

import { admitCandidate, candidateProblem, fetchCandidate, workDirectory } from './candidate.mjs';
import { COMMIT, RUN, VERSION, candidateRun, ciRun, fakeGithub, fixtureProduct, temporary } from './fixtures.test-helper.mjs';
import { archiveName } from './product.mjs';

const quiet = () => {};

function acme(t) {
  return fixtureProduct(temporary(t), 'acme');
}

test('a candidate is a successful build-only dispatch of the product workflow from main', t => {
  const product = acme(t);
  const args = { product, version: VERSION };
  assert.equal(candidateProblem(candidateRun(product), args), null);
  // The run's own commit is the main tip it was dispatched from, not the build.
  assert.equal(candidateProblem(candidateRun(product, { head_sha: 'c'.repeat(40) }), args), null);
  assert.equal(candidateProblem(candidateRun(product, { display_title: `Acme ${VERSION} • build-only` }), args), null);
  for (const [overrides, reason] of [
    [{ path: '.github/workflows/cd-other.yml@refs/heads/main' }, /not a cd-acme.yml dispatch/],
    [{ head_branch: 'feature' }, /from main/],
    [{ head_repository: { full_name: 'example/fork' } }, /in example\/acme/],
    [{ display_title: `Acme ${VERSION} • publish` }, /not a Acme 1.2.3 candidate/],
    [{ display_title: 'Acme 1.2.4 • candidate' }, /not a Acme 1.2.3 candidate/],
    [{ conclusion: 'failure' }, /has not succeeded/],
    [{ status: 'in_progress', conclusion: null }, /has not succeeded/],
  ]) {
    assert.match(candidateProblem(candidateRun(product, overrides), args), reason);
  }
});

test('fetching dispatches one candidate run for main, saves it and verifies every target', async t => {
  const product = acme(t);
  const github = fakeGithub(product);
  const result = await fetchCandidate({ product, version: VERSION, github, log: quiet });

  const work = workDirectory(product, VERSION);
  assert.equal(work, path.join(product.dir, 'dist', 'release', VERSION));
  assert.deepEqual(github.calls.filter(([kind]) => kind === 'dispatch'),
    [['dispatch', 'cd-acme.yml', { version: VERSION, commit: COMMIT }]]);
  assert.deepEqual(result, { work, artifacts: path.join(work, 'artifacts'), run: RUN, commit: COMMIT });
  assert.deepEqual(JSON.parse(fs.readFileSync(path.join(work, 'run.json'), 'utf8')), { commit: COMMIT, run: RUN });

  // A second fetch reuses the saved run and its download.
  const again = fakeGithub(product);
  await fetchCandidate({ product, version: VERSION, github: again, log: quiet });
  assert.equal(again.calls.some(([kind]) => kind === 'dispatch' || kind === 'download'), false);

  await assert.rejects(fetchCandidate({ product, version: VERSION, github: again, runId: 7, log: quiet }),
    /records run 4242/);
});

test('a just-dispatched run is saved before GitHub gives it its name', async t => {
  const product = acme(t);
  const running = candidateRun(product, { display_title: 'Acme Release', status: 'queued', conclusion: null });
  const github = fakeGithub(product, { run: running });
  // The watch ends with the named, successful run.
  github.watch = () => Object.assign(running, candidateRun(product));
  const result = await fetchCandidate({ product, version: VERSION, github, log: quiet });
  assert.equal(result.run, RUN);
  assert.deepEqual(JSON.parse(fs.readFileSync(path.join(result.work, 'run.json'), 'utf8')), { commit: COMMIT, run: RUN });
});

test('a candidate builds the named commit after main has moved on', async t => {
  const product = acme(t);
  const tip = 'c'.repeat(40);
  // The run is dispatched from the newer main tip; its artifacts record COMMIT.
  const github = fakeGithub(product, { run: candidateRun(product, { head_sha: tip }) });
  const result = await fetchCandidate({ product, version: VERSION, commit: COMMIT, github, log: quiet });

  assert.deepEqual(github.calls.filter(([kind]) => kind === 'dispatch'),
    [['dispatch', 'cd-acme.yml', { version: VERSION, commit: COMMIT }]]);
  assert.equal(github.calls.some(([kind, route]) => kind === 'api' && route === 'git/ref/heads/main'), false);
  assert.equal(result.commit, COMMIT);
  assert.deepEqual(JSON.parse(fs.readFileSync(path.join(result.work, 'run.json'), 'utf8')), { commit: COMMIT, run: RUN });

  await assert.rejects(fetchCandidate({ product, version: VERSION, commit: tip, github, log: quiet }),
    /records commit b{40}/);
  await assert.rejects(fetchCandidate({ product, version: VERSION, commit: 'main', github, log: quiet }),
    /full 40-character commit SHA/);
});

test('an adopted run built from an older commit needs that commit named', async t => {
  const tip = 'c'.repeat(40);
  const adopt = async (t, commit) => {
    const product = acme(t);
    const github = fakeGithub(product, { run: candidateRun(product, { head_sha: tip }) });
    return fetchCandidate({ product, version: VERSION, runId: RUN, commit, github, log: quiet });
  };
  assert.equal((await adopt(t, COMMIT)).commit, COMMIT);
  await assert.rejects(adopt(t), new RegExp(`does not match its candidate record for ${VERSION} at c{40}`));
});

test('a main tip without passing CI is tested first, and the candidate builds what CI tested', async t => {
  const product = acme(t);
  // Pull request runs do not count: they test the branch, not main.
  const github = fakeGithub(product, { ciRuns: [ciRun(product, { event: 'pull_request' })] });
  const result = await fetchCandidate({ product, version: VERSION, github, log: quiet });
  assert.deepEqual(github.calls.filter(([kind]) => kind === 'dispatch' || kind === 'watch'), [
    ['dispatch', 'ci-acme.yml', {}],
    ['watch', 77],
    ['dispatch', 'cd-acme.yml', { version: VERSION, commit: COMMIT }],
  ]);
  assert.equal(result.commit, COMMIT);
});

test('a CI run already in progress on the commit is waited for, not repeated', async t => {
  const product = acme(t);
  const github = fakeGithub(product, { ciRuns: [ciRun(product, { status: 'in_progress', conclusion: null })] });
  await fetchCandidate({ product, version: VERSION, github, log: quiet });
  assert.deepEqual(github.calls.filter(([kind]) => kind === 'dispatch' || kind === 'watch').map(call => call[1]),
    [77, 'cd-acme.yml']);
});

test('failing CI stops the release before a candidate is dispatched or saved', async t => {
  const product = acme(t);
  const github = fakeGithub(product, { ciRuns: [], ci: ciRun(product, { conclusion: 'failure' }) });
  await assert.rejects(fetchCandidate({ product, version: VERSION, github, log: quiet }),
    /ci-acme.yml run 77 did not pass.*actions\/runs\/77/);
  assert.equal(github.calls.some(([kind, workflow]) => kind === 'dispatch' && workflow === 'cd-acme.yml'), false);
  assert.equal(fs.existsSync(path.join(workDirectory(product, VERSION), 'run.json')), false);
});

test('a named commit must already have passed CI, since a dispatch tests only the main tip', async t => {
  const product = acme(t);
  const github = fakeGithub(product, { ciRuns: [ciRun(product, { conclusion: 'failure' })] });
  await assert.rejects(fetchCandidate({ product, version: VERSION, commit: COMMIT, github, log: quiet }),
    /has not passed on b{40}\. Omit --commit/);
  assert.equal(github.calls.some(([kind]) => kind === 'dispatch'), false);
});

test('a candidate whose bytes differ from its record is refused', async t => {
  const product = acme(t);
  const target = product.targets[2];
  const github = fakeGithub(product);
  const result = await fetchCandidate({ product, version: VERSION, github, log: quiet });
  fs.appendFileSync(path.join(result.artifacts, `acme-${target}`, archiveName('acme', VERSION, target)), 'tampered');
  await assert.rejects(fetchCandidate({ product, version: VERSION, github, log: quiet }),
    /does not match its candidate record/);
});

test('a failed run is not a candidate and is reported with its page', async t => {
  const product = acme(t);
  const github = fakeGithub(product, { run: candidateRun(product, { conclusion: 'failure' }) });
  await assert.rejects(fetchCandidate({ product, version: VERSION, github, runId: RUN, log: quiet }),
    /has not succeeded.*actions\/runs\/4242/);
  assert.equal(github.calls.some(([kind]) => kind === 'download'), false);
});

test('an adopted run of another product or version is refused without pinning the folder', async t => {
  const product = acme(t);
  for (const run of [
    candidateRun(product, { path: '.github/workflows/cd-other.yml@refs/heads/main' }),
    candidateRun(product, { display_title: 'Acme 1.2.4 • candidate' }),
  ]) {
    await assert.rejects(fetchCandidate({ product, version: VERSION, github: fakeGithub(product, { run }), runId: RUN, log: quiet }),
      /not a/);
    assert.equal(fs.existsSync(path.join(workDirectory(product, VERSION), 'run.json')), false);
  }
});

test('admission requires the candidate commit on main and every artifact still available', t => {
  const product = acme(t);
  const args = { product, version: VERSION, commit: COMMIT, runId: RUN, head: 'a'.repeat(40) };
  admitCandidate({ ...args, github: fakeGithub(product) });
  admitCandidate({ ...args, github: fakeGithub(product, { compare: 'identical' }) });
  assert.throws(() => admitCandidate({ ...args, github: fakeGithub(product, { compare: 'diverged' }) }),
    /is not on main/);
  assert.throws(() => admitCandidate({ ...args, github: fakeGithub(product, { artifacts: ['acme-x86_64-apple-darwin'] }) }),
    /no longer has acme-x86_64-unknown-linux-gnu/);
  // A run dispatched before the commit existed on main did not build it.
  const tip = 'c'.repeat(40);
  const github = fakeGithub(product, {
    run: candidateRun(product, { head_sha: tip }),
    compare: route => (route.endsWith(`...${tip}`) ? 'behind' : 'ahead'),
  });
  assert.throws(() => admitCandidate({ ...args, github }), /run 4242 was dispatched from/);
  // A run dispatched from a later tip that contains the commit is admitted.
  admitCandidate({ ...args, github: fakeGithub(product, { run: candidateRun(product, { head_sha: tip }) }) });
});
