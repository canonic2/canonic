import assert from 'node:assert/strict';
import fs from 'node:fs';
import path from 'node:path';
import test from 'node:test';

import { admitCandidate, candidateProblem, fetchCandidate, workDirectory } from './candidate.mjs';
import { COMMIT, RUN, VERSION, candidateRun, fakeGithub, fixtureProduct, temporary } from './fixtures.test-helper.mjs';
import { archiveName } from './product.mjs';

const quiet = () => {};

function acme(t) {
  return fixtureProduct(temporary(t), 'acme');
}

test('a candidate is a successful build-only dispatch of the product workflow from main', t => {
  const product = acme(t);
  const args = { product, version: VERSION, commit: COMMIT };
  assert.equal(candidateProblem(candidateRun(product), args), null);
  assert.equal(candidateProblem(candidateRun(product, { display_title: `Acme ${VERSION} • build-only` }), args), null);
  for (const [overrides, reason] of [
    [{ path: '.github/workflows/cd-other.yml@refs/heads/main' }, /not a cd-acme.yml dispatch/],
    [{ head_branch: 'feature' }, /from main/],
    [{ head_repository: { full_name: 'example/fork' } }, /in example\/acme/],
    [{ display_title: `Acme ${VERSION} • publish` }, /not a Acme 1.2.3 candidate/],
    [{ display_title: 'Acme 1.2.4 • candidate' }, /not a Acme 1.2.3 candidate/],
    [{ head_sha: 'c'.repeat(40) }, /not b{40}/],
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
  assert.throws(() => admitCandidate({ ...args, commit: 'c'.repeat(40), github: fakeGithub(product) }),
    /not c{40}/);
});
