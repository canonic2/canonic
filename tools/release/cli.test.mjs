import assert from 'node:assert/strict';
import fs from 'node:fs';
import path from 'node:path';
import test from 'node:test';

import { workDirectory } from './candidate.mjs';
import { main } from './cli.mjs';
import { COMMIT, RUN, VERSION, fakeGithub, fixtureProduct, temporary } from './fixtures.test-helper.mjs';
import { afterInstallCommands, loadProduct, parseAfterInstall } from './product.mjs';

const quiet = () => {};

test('publish promotes the saved candidate run and confirms the release', async t => {
  const root = temporary(t);
  const product = fixtureProduct(root, 'acme');
  const github = fakeGithub(product);
  await assert.rejects(main(['publish', 'acme', VERSION], { root, github, log: quiet }), /No Acme 1\.2\.3 candidate/);
  assert.equal(github.calls.length, 0);

  const work = workDirectory(product, VERSION);
  fs.mkdirSync(work, { recursive: true });
  fs.writeFileSync(path.join(work, 'run.json'), JSON.stringify({ commit: COMMIT, run: RUN }));
  await main(['publish', 'acme', VERSION], { root, github, log: quiet });
  assert.deepEqual(github.calls.filter(([kind]) => kind === 'dispatch'),
    [['dispatch', 'cd-acme.yml', { version: VERSION, commit: COMMIT, candidate_run: String(RUN) }]]);
  assert.ok(github.calls.some(([kind, route]) => kind === 'api' && route === `releases/tags/acme/v${VERSION}`));
});

test('Testrun builds and verifies a candidate before a separate publication dispatch', async t => {
  const root = temporary(t);
  const product = fixtureProduct(root, 'testrun', { repository: 'example/products', binary: 'bin/testrun' });
  const github = fakeGithub(product, { ciRuns: [] });
  const options = { root, github, log: quiet };
  const dispatches = () => github.calls.filter(([kind]) => kind === 'dispatch');
  await main(['candidate', 'testrun', VERSION], options);
  assert.deepEqual(dispatches(), [
    ['dispatch', 'ci-testrun.yml', {}],
    ['dispatch', 'cd-testrun.yml', { version: VERSION, commit: COMMIT }],
  ]);
  assert.equal(github.calls.filter(([kind]) => kind === 'attestations').length, 6);
  await main(['publish', 'testrun', VERSION], options);
  assert.deepEqual(dispatches().slice(2), [
    ['dispatch', 'cd-testrun.yml', { version: VERSION, commit: COMMIT, candidate_run: String(RUN) }],
  ]);
});

test('a package folder supplies the product and options override it', t => {
  const root = temporary(t);
  fixtureProduct(root, 'widget');
  const product = loadProduct(root, path.join(root, 'packages', 'widget'));
  assert.deepEqual(
    { ...product, dir: undefined },
    {
      dir: undefined, name: 'widget', title: 'Widget', repository: 'example/acme', workflow: 'cd-widget.yml',
      ci: 'ci-widget.yml', binary: 'bin/widget', optional: [], share: 'share/widget', targets: product.targets,
      mcpServer: undefined, afterInstall: [{ run: ['{binary}', 'publish-runner'], platforms: ['darwin'] }], attested: true,
    });
  assert.equal(product.targets.length, 6);
  assert.deepEqual(afterInstallCommands(product, '/b/widget', 'darwin'), [['/b/widget', 'publish-runner']]);
  assert.deepEqual(afterInstallCommands(product, '/b/widget', 'linux'), []);

  // A package needs no release.json when the options say everything.
  fs.mkdirSync(path.join(root, 'packages', 'bare'));
  const bare = loadProduct(root, 'bare', {
    repository: 'example/private', workflow: 'release.yml', ci: 'checks.yml', targets: 'x86_64-apple-darwin', optional: 'bare-helper',
    'mcp-server': 'mcp serve', 'after-install': ['darwin,linux: {binary} setup --quiet'],
  });
  assert.deepEqual(bare.mcpServer, ['mcp', 'serve']);
  assert.deepEqual([bare.title, bare.binary, bare.optional, bare.workflow, bare.ci, bare.targets],
    ['Bare', 'bare', ['bare-helper'], 'release.yml', 'checks.yml', ['x86_64-apple-darwin']]);
  assert.deepEqual(bare.afterInstall, [{ run: ['{binary}', 'setup', '--quiet'], platforms: ['darwin', 'linux'] }]);
  assert.deepEqual(parseAfterInstall('{binary} register'), { run: ['{binary}', 'register'] });
});

test('every package release.json in this repository loads', () => {
  const root = path.resolve(import.meta.dirname, '..', '..');
  const packages = fs.readdirSync(path.join(root, 'packages'))
    .filter(name => fs.existsSync(path.join(root, 'packages', name, 'release.json')));
  for (const name of packages) loadProduct(root, name);
});

test('commands validate their package, version and options', async t => {
  const root = temporary(t);
  const product = fixtureProduct(root, 'acme');
  const options = { root, github: fakeGithub(product), log: quiet };
  await assert.rejects(main(['candidate', 'missing', VERSION], options), /No package folder/);
  fs.mkdirSync(path.join(root, 'packages', 'norepo'));
  await assert.rejects(main(['candidate', 'norepo', VERSION], options), /Set "repository"/);
  await assert.rejects(main(['candidate', 'acme', 'v1'], options), /stable MAJOR\.MINOR\.PATCH/);
  await assert.rejects(main(['install', 'acme', VERSION], options), /--candidate VERSION/);
  await assert.rejects(main(['candidate', 'acme', VERSION, '--run', 'x'], options), /Actions run ID/);
  await assert.rejects(main(['install', 'acme', '--candidate', VERSION, '--with', 'other'], options), /no optional executable other/);
  await assert.rejects(main(['install', 'acme', '--candidate', VERSION, '--optional', '../evil'], options), /lists file names/);
  await assert.rejects(main(['install', 'acme', '--candidate', VERSION, '--mcp-server', ''], options), /arguments that start acme's MCP server/);
  await assert.rejects(main(['release', 'acme'], options), /Unknown command/);
});
