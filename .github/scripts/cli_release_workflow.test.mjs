import assert from 'node:assert/strict';
import { spawnSync } from 'node:child_process';
import fs from 'node:fs';
import test from 'node:test';

const workflow = fs.readFileSync(new URL('../workflows/cd-cli-release.yml', import.meta.url), 'utf8');
const publish = workflow.slice(workflow.indexOf('\n  publish:\n'));
const beforePublish = workflow.slice(0, workflow.indexOf('\n  publish:\n'));

test('release writes use a repository-scoped App token with workflow permission', () => {
  const tokenStep = publish.slice(publish.indexOf('      - name: Create a release token'),
    publish.indexOf('      - name: Verify signed candidates and publish GitHub release'));
  assert.match(tokenStep, /uses: actions\/create-github-app-token@[a-f0-9]{40}/);
  // With no selector override the action scopes the token to this repository.
  assert.doesNotMatch(tokenStep, /^\s+(?:owner|repositories|enterprise):/m);
  assert.match(tokenStep, /permission-contents: write/);
  assert.match(tokenStep, /permission-workflows: write/);
  assert.doesNotMatch(tokenStep, /skip-token-revoke: true/);
  assert.match(publish, /GH_TOKEN: \$\{\{ steps\.release-token\.outputs\.token \}\}/);
  assert.doesNotMatch(publish, /GH_TOKEN: \$\{\{ github\.token \}\}/);
});

test('App credentials are confined to admitted publication in its protected environment', () => {
  assert.match(publish, /needs: admit-candidate\n\s+if: \*trusted-publish/);
  assert.match(publish, /environment: github-release/);
  assert.match(publish, /permissions:\n\s+actions: read\n\s+contents: read/);
  assert.doesNotMatch(beforePublish, /RELEASE_APP_|release-token\.outputs\.token/);
  assert.match(beforePublish, /if: &trusted-publish .*github\.repository == 'canonic2\/canonic'.*github\.event_name == 'workflow_dispatch'.*github\.ref == 'refs\/heads\/main'/);
});

test('configuration fails early and artifact downloads retain the built-in read token', () => {
  const configuration = publish.indexOf('      - name: Check release App configuration');
  const download = publish.indexOf('      - name: Download the admitted candidate');
  const build = publish.indexOf('      - name: Build the publisher');
  const mint = publish.indexOf('      - name: Create a release token');
  assert.ok(configuration >= 0 && configuration < download && download < build && build < mint);
  assert.match(publish, /\$\{RELEASE_APP_CLIENT_ID:\?Set RELEASE_APP_CLIENT_ID/);
  assert.match(publish, /\$\{RELEASE_APP_PRIVATE_KEY:\?Set RELEASE_APP_PRIVATE_KEY/);
  assert.match(publish.slice(build, mint), /cargo build --locked --package xtask/);
  assert.match(publish.slice(download, mint), /run-id: \$\{\{ inputs\.candidate_run \}\}/);
  assert.match(publish.slice(download, mint), /github-token: \$\{\{ github\.token \}\}/);
  assert.match(publish, /cargo xtask release "\$RELEASE_VERSION" --artifacts .* --commit "\$RELEASE_COMMIT"/);
});

test('missing release credentials produce actionable errors without printing values', () => {
  const block = publish.slice(publish.indexOf('      - name: Check release App configuration'),
    publish.indexOf("      # The candidate's own commit"));
  const script = block.slice(block.indexOf('        run: |\n') + '        run: |\n'.length);
  const run = env => spawnSync('/bin/bash', ['--noprofile', '--norc', '-ec', script],
    { env, encoding: 'utf8' });
  const missingClient = run({});
  assert.notEqual(missingClient.status, 0);
  assert.match(missingClient.stderr, /Set RELEASE_APP_CLIENT_ID in the github-release environment/);
  const missingKey = run({ RELEASE_APP_CLIENT_ID: 'test-client' });
  assert.notEqual(missingKey.status, 0);
  assert.match(missingKey.stderr, /Set RELEASE_APP_PRIVATE_KEY in the github-release environment/);
  const configured = run({ RELEASE_APP_CLIENT_ID: 'test-client', RELEASE_APP_PRIVATE_KEY: 'test-key' });
  assert.equal(configured.status, 0, configured.stderr);
  assert.equal(configured.stdout + configured.stderr, '');
});
