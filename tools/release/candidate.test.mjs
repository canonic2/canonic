import assert from 'node:assert/strict';
import fs from 'node:fs';
import path from 'node:path';
import test from 'node:test';

import { admitCandidate, candidateProblem, fetchCandidate, workDirectory } from './candidate.mjs';
import { COMMIT, RUN, VERSION, attestation, candidateRun, ciRun, fakeGithub, fixtureProduct, temporary } from './fixtures.test-helper.mjs';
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
  // Following the run can fail; the next call resumes it, not a duplicate.
  const work = workDirectory(product, VERSION);
  const { watch } = github;
  github.watch = () => { throw new Error('gh: Not Found (HTTP 404)'); };
  await assert.rejects(fetchCandidate({ product, version: VERSION, github, log: quiet }), /404/);
  assert.deepEqual(fs.readdirSync(work), ['run.json']);
  // The watch ends with the named, successful run.
  github.watch = (...args) => {
    Object.assign(running, candidateRun(product));
    return watch(...args);
  };
  assert.equal(github.calls.filter(([kind]) => kind === 'dispatch').length, 1);
  const result = await fetchCandidate({ product, version: VERSION, github, log: quiet });
  assert.equal(result.run, RUN);
  assert.equal(github.calls.filter(([kind]) => kind === 'dispatch').length, 1);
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
    ['watch', RUN],
  ]);
  assert.equal(result.commit, COMMIT);
});

test('a CI run already in progress on the commit is waited for, not repeated', async t => {
  const product = acme(t);
  const github = fakeGithub(product, { ciRuns: [ciRun(product, { status: 'in_progress', conclusion: null })] });
  await fetchCandidate({ product, version: VERSION, github, log: quiet });
  assert.deepEqual(github.calls.filter(([kind]) => kind === 'dispatch' || kind === 'watch').map(call => call[1]),
    [77, 'cd-acme.yml', RUN]);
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

test('a failed saved run names both recoveries, and --new replaces it but keeps its record', async t => {
  const product = acme(t);
  const work = workDirectory(product, VERSION);
  const kept = `${work}-run-${RUN}`;
  const state = folder => JSON.parse(fs.readFileSync(path.join(folder, 'run.json'), 'utf8'));
  const failed = fakeGithub(product, { run: candidateRun(product, { conclusion: 'failure' }) });
  const fetch = options => fetchCandidate({ product, version: VERSION, log: quiet, ...options });
  await assert.rejects(fetch({ github: failed }), /has not succeeded/);

  // The same commit resumes the failed run, and the error says how to go on.
  await assert.rejects(fetch({ github: failed, commit: COMMIT }), error => {
    assert.match(error.message, /gh run rerun 4242 -R example\/acme --failed/);
    assert.match(error.message, /cli\.mjs candidate \S*packages\/acme 1\.2\.3 --new/);
    assert.ok(error.message.includes(`keeps ${work} as ${kept}`));
    return true;
  });
  assert.equal(failed.calls.filter(([kind]) => kind === 'dispatch').length, 1);

  // A replacement that cannot start leaves the saved run in place.
  const untested = fakeGithub(product, { ciRuns: [] });
  await assert.rejects(fetch({ github: untested, commit: COMMIT, fresh: true }), /has not passed/);
  const other = fakeGithub(product, { run: candidateRun(product, { id: 7, display_title: 'Acme 1.2.4 • candidate' }) });
  await assert.rejects(fetch({ github: other, runId: 7, fresh: true }), /not a Acme 1\.2\.3 candidate/);
  assert.equal(state(work).run, RUN);
  assert.equal(fs.existsSync(kept), false);

  const next = fakeGithub(product, {
    run: candidateRun(product, { id: 4343 }),
    attestations: file => [attestation(product, file, {
      runInvocationURI: 'https://github.com/example/acme/actions/runs/4343/attempts/1',
    })],
  });
  const result = await fetch({ github: next, commit: COMMIT, fresh: true });
  assert.equal(result.run, 4343);
  assert.equal(state(work).run, 4343);
  assert.equal(state(kept).run, RUN);
});

test('files the saved run did not attest are refused, fresh or resumed', async t => {
  const repository = 'https://github.com/example/acme';
  const attested = certificate => (product, file) => [attestation(product, file, certificate)];
  for (const [attestations, reason] of [
    [attested({ runInvocationURI: `${repository}/actions/runs/42421/attempts/1` }), /was not built by cd-acme.yml run 4242/],
    [attested({ buildConfigURI: `${repository}/.github/workflows/cd-other.yml@refs/heads/main` }), /was not built by/],
    [() => [], /was not built by/],
  ]) {
    const product = acme(t);
    const github = fakeGithub(product, { attestations: file => attestations(product, file) });
    await assert.rejects(fetchCandidate({ product, version: VERSION, github, log: quiet }), reason);
  }

  // A resumed candidate is checked again. The attestations are the run's own,
  // from two attempts; only the second covers the final files.
  const product = acme(t);
  const run = new Map();
  const github = fakeGithub(product, {
    attestations: file => {
      if (!run.has(file)) {
        run.set(file, [
          { ...attestation(product, file), subjects: [] },
          attestation(product, file, { runInvocationURI: `${repository}/actions/runs/${RUN}/attempts/2` }),
        ]);
      }
      return run.get(file);
    },
  });
  const resume = () => fetchCandidate({ product, version: VERSION, github, log: quiet });
  const { artifacts } = await resume();
  const target = product.targets[0];
  const folder = path.join(artifacts, `acme-${target}`);
  const archive = path.join(folder, archiveName('acme', VERSION, target));
  // The signing job adds this signature after the files are attested.
  fs.writeFileSync(`${archive}.ml-dsa-65.sig`, 'signature');
  await resume();
  fs.appendFileSync(`${archive}.sigstore.json`, ' ');
  await assert.rejects(resume(), /did not attest acme-\S+\.sigstore\.json in /);
});

test('a product whose workflow attests nothing opts out in release.json', async t => {
  const product = fixtureProduct(temporary(t), 'acme', { repository: 'example/acme', attested: false });
  const github = fakeGithub(product);
  await fetchCandidate({ product, version: VERSION, github, log: quiet });
  assert.equal(github.calls.some(([kind]) => kind === 'attestations'), false);
  assert.throws(() => fixtureProduct(temporary(t), 'acme', { repository: 'example/acme', attested: 'no' }), /"attested"/);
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
