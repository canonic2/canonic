import assert from 'node:assert/strict';
import { createHash } from 'node:crypto';
import fs from 'node:fs';
import path from 'node:path';
import test from 'node:test';
import { temporary } from '../../tools/release/fixtures.test-helper.mjs';
import { pollDelay } from '../../tools/release/github.mjs';
import { identity as sourceIdentity, inventory, manifest, targets, validateRun, verify } from './testrun-qualification.mjs';

const identity = { schema: 1, product: 'testrun', version: '1.2.3', commit: 'a'.repeat(40),
  builder: 'b'.repeat(64), tooling: 'c'.repeat(64) };

test('promotion binds the qualified source when orchestration on main has advanced', () => {
  const commit = 'd'.repeat(40);
  const digest = value => createHash('sha256').update(value).digest('hex');
  const git = (program, args) => {
    assert.equal(program, 'git');
    const tree = args[2] === commit
      ? (args.includes('packages/testrun/xtask') ? 'qualified builder' : 'qualified tooling')
      : 'different current main';
    return Buffer.from(tree);
  };
  assert.deepEqual(sourceIdentity(commit, '1.2.3', git), {
    schema: 1, product: 'testrun', version: '1.2.3', commit,
    builder: digest('qualified builder'), tooling: digest('qualified tooling'),
  });
});

function build(root, target, run = '10') {
  const folder = path.join(root, 'qualified-' + target);
  const dir = path.join(folder, 'output');
  fs.mkdirSync(dir, { recursive: true });
  const { version, commit } = identity;
  const archive = 'testrun-1.2.3-' + target + (target.endsWith('msvc') ? '.zip' : '.tar.gz');
  const file = path.join(dir, archive);
  const bytes = target + run;
  const sha256 = createHash('sha256').update(bytes).digest('hex');
  fs.writeFileSync(file, bytes);
  fs.writeFileSync(file + '.sha256', sha256 + '  ' + archive + '\n');
  if (target.endsWith('linux-gnu')) fs.writeFileSync(file + '.linux.json', '{}');
  fs.writeFileSync(path.join(dir, 'candidate.json'), JSON.stringify({ archive, version, commit, target, sha256 }));
  fs.writeFileSync(path.join(folder, 'receipt.json'), JSON.stringify({
    identity, target, run, environment: { rust: 'host: ' + target }, files: inventory(dir, identity, target),
  }));
  return { folder, file };
}

test('one damaged target can be replaced while five retain their original provenance', t => {
  const root = temporary(t);
  const [{ file }] = targets.map(target => build(root, target));
  const original = manifest(root, identity, '10');
  fs.appendFileSync(file, 'changed');
  assert.throws(() => manifest(root, identity, '10'));
  build(root, targets[0], '11');
  const recovered = manifest(root, identity, '11');
  assert.notDeepEqual(original.archives[targets[0]], recovered.archives[targets[0]]);
  for (const target of targets.slice(1)) assert.deepEqual(original.archives[target], recovered.archives[target]);
  fs.unlinkSync(file + '.linux.json');
  assert.throws(() => manifest(root, identity, '11'));
});

test('changing any binding or adding a file invalidates reuse', t => {
  const { folder, file } = build(temporary(t), targets[0]);
  for (const key of Object.keys(identity)) {
    assert.throws(() => verify(folder, { ...identity, [key]: 'changed' }, targets[0]));
  }
  assert.throws(() => verify(folder, identity, targets[1]));
  fs.writeFileSync(file + '.extra', 'unreviewed');
  assert.throws(() => verify(folder, identity, targets[0]));
});

test('only completed main CI at the same source is eligible for recovery', () => {
  const run = { id: 10, head_repository: { full_name: 'canonic2/canonic' }, path: '.github/workflows/ci-testrun.yml', event: 'workflow_dispatch',
    head_branch: 'main', head_sha: identity.commit, status: 'completed', conclusion: 'failure' };
  validateRun(run, '10', identity.commit, true);
  assert.throws(() => validateRun(run, '10', identity.commit, false));
  for (const key of Object.keys(run)) {
    assert.throws(() => validateRun({ ...run, [key]: 'other' }, '10', identity.commit, true));
  }
});

test('polls slowly and respects retry and quota reset headers', () => {
  assert.equal(pollDelay(new Headers()), 30000);
  assert.equal(pollDelay(new Headers({ 'retry-after': '65' })), 65000);
  assert.equal(pollDelay(new Headers({ 'x-ratelimit-remaining': '0', 'x-ratelimit-reset': '120' }), 10000), 111000);
});
