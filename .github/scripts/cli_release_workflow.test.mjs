import assert from 'node:assert/strict';
import { spawnSync } from 'node:child_process';
import fs from 'node:fs';
import os from 'node:os';
import path from 'node:path';
import test from 'node:test';

const workflow = fs.readFileSync(new URL('../workflows/cd-cli-release.yml', import.meta.url), 'utf8');
const publish = workflow.slice(workflow.indexOf('\n  publish:\n'));
const beforePublish = workflow.slice(0, workflow.indexOf('\n  publish:\n'));

test('signed checks run after promotion skips the build jobs', () => {
  for (const [job, next, prerequisite] of [
    ['smoke-windows', 'sign-macos', 'sign-windows'],
    ['notarize-wait', 'admit-candidate', 'sign-macos'],
  ]) {
    const section = workflow.slice(workflow.indexOf('\n  ' + job + ':\n'), workflow.indexOf('\n  ' + next + ':\n'));
    assert.match(section, /!cancelled\(\)/);
    assert.ok(section.includes("needs." + prerequisite + ".result == 'success'"));
    assert.match(section, /github\.ref == 'refs\/heads\/main'/);
  }
});

test('promotion fetches the qualified source before checking its identity', () => {
  const promote = workflow.slice(workflow.indexOf('\n  promote:\n'), workflow.indexOf('\n  build-linux:\n'));
  const fetch = promote.indexOf('git fetch --no-tags --depth=1 origin "$RELEASE_COMMIT"');
  const verify = promote.indexOf('node .github/scripts/testrun-qualification.mjs promote');
  assert.ok(fetch >= 0 && fetch < verify);
});

test('all public CLI workflows delegate candidate and publication to the same job', () => {
  for (const product of ['hub', 'shield', 'testrun']) {
    const release = fs.readFileSync(new URL(`../workflows/cd-${product}.yml`, import.meta.url), 'utf8');
    assert.deepEqual([...release.split('\njobs:\n')[1].matchAll(/^  ([\w-]+):/gm)].map(m => m[1]), ['release']);
    assert.match(release, /uses: \.\/\.github\/workflows\/cd-cli-release\.yml/);
    assert.ok(release.includes('product: ' + product));
    assert.ok(release.includes("inputs.candidate_run && 'publish' || 'candidate'"));
    assert.ok(release.includes('candidate_run: ${{ inputs.candidate_run }}'));
  }
});

test('promotion uses the verified CI run for both downloads and the receipt comparison', () => {
  const promote = workflow.slice(workflow.indexOf('\n  promote:\n'), workflow.indexOf('\n  build-linux:\n'));
  assert.equal(promote.match(/run-id: \$\{\{ needs\.preflight\.outputs\.ci_run \}\}/g)?.length, 2);
  assert.match(promote, /CI_RUN: \$\{\{ needs\.preflight\.outputs\.ci_run \}\}/);
});

test('only a successful main qualification for the requested commit supplies release inputs', t => {
  const directory = fs.mkdtempSync(path.join(os.tmpdir(), 'cli-preflight-'));
  t.after(() => fs.rmSync(directory, { recursive: true, force: true }));
  const output = path.join(directory, 'output');
  const preflight = fs.readFileSync(new URL('../workflows/cd-preflight.yml', import.meta.url), 'utf8');
  const script = preflight.split('        run: |\n')[1];
  const commit = 'a'.repeat(40);
  const run = { path: '.github/workflows/ci-testrun.yml', head_sha: commit, head_branch: 'main',
    head_repository: { full_name: 'canonic2/canonic' }, event: 'workflow_dispatch', status: 'completed', conclusion: 'success' };
  const jobs = ['Test / Linux', 'Test / macOS', 'Test / Windows x64', 'Test / Windows ARM64',
    'Release scripts / Test', 'Release qualification'].map(name => ({ name, conclusion: 'success' }));
  const check = (override = {}, results = jobs, id = '77') => {
    fs.writeFileSync(output, '');
    const result = spawnSync('/bin/bash', ['--noprofile', '--norc', '-c', `
      gh() {
        case "$*" in
          *compare/*) echo identical ;;
          *workflows/ci-testrun.yml/runs*) echo "$RUN" ;;
          "run view 77 "*) echo "$JOBS" ;;
          *) exit 1 ;;
        esac
      }
      ${script}`], { encoding: 'utf8', env: {
      PATH: process.env.PATH, GITHUB_REPOSITORY: 'canonic2/canonic', GITHUB_REF: 'refs/heads/main',
      RELEASE_COMMIT: commit, PRODUCT: 'testrun', GITHUB_SHA: commit, GITHUB_OUTPUT: output,
      RUN: JSON.stringify({ workflow_runs: id ? [{ id, ...run, ...override }] : [] }),
      JOBS: JSON.stringify({ jobs: results }),
    } });
    return { ...result, output: fs.readFileSync(output, 'utf8') };
  };
  const passed = check();
  assert.equal(passed.status, 0, passed.stderr);
  assert.match(passed.output, /^ci_run=77$/m);
  const skippedMac = jobs.map(job => job.name === 'Test / macOS' ? { ...job, conclusion: 'skipped' } : job);
  for (const failed of [check({ head_sha: 'b'.repeat(40) }), check({ event: 'push' }),
    check({ head_branch: 'other' }), check({ head_repository: { full_name: 'fork/canonic' } }),
    check({ conclusion: 'failure' }), check({}, skippedMac), check({}, jobs.slice(0, -1)), check({}, jobs, '')]) {
    assert.notEqual(failed.status, 0);
    assert.doesNotMatch(failed.output, /ci_run=/);
  }
});

test('macOS release jobs use clean NoMac VMs and retain Intel execution and protected signing', () => {
  const build = workflow.slice(workflow.indexOf('\n  build-macos:\n'), workflow.indexOf('\n  sign-linux:\n'));
  assert.match(build, /runner: nomac, target: x86_64-apple-darwin/);
  assert.match(build, /runner: nomac, target: aarch64-apple-darwin/);
  assert.match(build, /arch -x86_64/);
  assert.match(build, /rustup toolchain install "\$toolchain"/);
  assert.match(build, /toolchain="\$\{toolchain%-aarch64-apple-darwin\}-x86_64-apple-darwin"/);
  assert.match(build, /RUSTUP_TOOLCHAIN=%s/);
  assert.match(build, /cargo xtask release-build "\$RELEASE_VERSION" "\$RELEASE_TARGET"/);
  const sign = workflow.slice(workflow.indexOf('\n  sign-macos:\n'), workflow.indexOf('\n  notarize-wait:\n'));
  assert.match(sign, /needs: \[build-macos, promote\]/);
  assert.match(sign, /needs\.build-macos\.result == 'success' \|\| needs\.promote\.result == 'success'/);
  assert.match(sign, /runs-on: nomac/);
  assert.match(sign, /environment: macos-release/);
  assert.match(sign, /arch -x86_64/);
  assert.doesNotMatch(workflow, /macos-(?:latest|\d)|nomac-cache/);
});

test('only dispatched CI runs macOS tests on clean NoMac VMs', () => {
  for (const name of ['ci-rust', 'ci-hub']) {
    const ci = fs.readFileSync(new URL(`../workflows/${name}.yml`, import.meta.url), 'utf8');
    const macos = ci.slice(ci.indexOf('\n  macos:\n'));
    const inputGuard = name === 'ci-rust' ? ' && inputs.macos' : '';
    assert.equal(macos.match(/^    if: (.+)$/m)?.[1], "github.event_name == 'workflow_dispatch'" + inputGuard);
    if (name === 'ci-hub') assert.match(ci, /^      macos: false$/m);
    assert.match(macos, /runs-on: nomac\n/);
    assert.doesNotMatch(macos, /macos-(?:latest|\d)|runs-on:.*head\.repo|runs-on:.*inputs\.package|runs-on: nomac-cache/);
    assert.match(macos, /uses: \.\/\.github\/actions\/setup-rust-macos/);
    assert.match(ci, /persist-credentials: false/);
    assert.doesNotMatch(ci, /pull_request_target|secrets\./);
  }
});

test('Testrun reserves both Mac archives and six-target qualification for dispatched CI', () => {
  const ci = fs.readFileSync(new URL('../workflows/ci-testrun.yml', import.meta.url), 'utf8');
  const archives = ci.slice(ci.indexOf('\n  archives-macos:\n'), ci.indexOf('\n  qualification:\n'));
  const qualification = ci.slice(ci.indexOf('\n  qualification:\n'));
  assert.match(archives, /^    if: github\.event_name == 'workflow_dispatch'$/m);
  assert.match(archives, /runner: nomac, target: x86_64-apple-darwin/);
  assert.match(archives, /runner: nomac, target: aarch64-apple-darwin/);
  assert.match(qualification, /^    if: github\.event_name == 'workflow_dispatch'$/m);
  assert.match(qualification, /^    needs: .*archives-linux, archives-windows, archives-macos/m);
});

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
  assert.match(publish, /needs\.admit-candidate\.result == 'success'/);
  assert.match(publish, /needs: admit-candidate\n/);
  assert.doesNotMatch(publish, /inputs\.product ==|github\.run_id/);
  assert.match(beforePublish, /admit-candidate:\n.*"hub","shield","testrun"/);
  assert.match(publish, /environment: github-release/);
  assert.match(publish, /permissions:\n\s+actions: read\n\s+contents: read/);
  assert.doesNotMatch(beforePublish, /RELEASE_APP_|release-token\.outputs\.token/);
  assert.match(beforePublish, /if: inputs\.candidate_run != '' .*github\.repository == 'canonic2\/canonic'.*github\.event_name == 'workflow_dispatch'.*github\.ref == 'refs\/heads\/main'/);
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
