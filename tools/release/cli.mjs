#!/usr/bin/env node
// node tools/release/cli.mjs <command> PACKAGE ...: the one release flow.
// See tools/release/README.md.

import path from 'node:path';
import { fileURLToPath } from 'node:url';
import { parseArgs } from 'node:util';

import { admitCandidate, checkRunId, checkVersion, fetchCandidate, readState, workDirectory } from './candidate.mjs';
import { github as defaultGithub } from './github.mjs';
import { installCandidate } from './install.mjs';
import { PRODUCT_OPTIONS, loadProduct } from './product.mjs';

const ROOT = path.resolve(path.dirname(fileURLToPath(import.meta.url)), '..', '..');

export const USAGE = `Usage: node tools/release/cli.mjs <command> PACKAGE ...

PACKAGE is a package folder, or a name under packages/. Its release.json
describes the product; these options override it:
  --name NAME          artifact and tag prefix (default: the folder name)
  --title TITLE        name in release run titles (default: Name)
  --repository O/N     GitHub repository that builds and publishes it
  --workflow FILE      release workflow (default: cd-NAME.yml)
  --ci FILE            CI that must pass on main first (default: ci-NAME.yml)
  --binary PATH        executable inside the archive folder (default: NAME)
  --optional A,B       executables beside it that install adds on request
  --share PATH         resource folder installed under PREFIX/share
  --targets A,B        release targets (default: the six Rust targets)
  --mcp-server ARGS    arguments that start its MCP server, which install
                       checks (default: no check)
  --after-install CMD  '[PLATFORMS:] PROGRAM ARGS', {binary} for the
                       installed executable; repeatable

Commands:
  candidate PACKAGE VERSION [--commit SHA] [--run ID] [--new]
      Build the signed candidate for VERSION from SHA, a commit on main
      with successful product CI (default: the main tip, after running
      product CI on main when it has not passed there), in a build-only
      release run, or adopt run ID (built from SHA, default its own main
      tip); wait for it and download and verify it into
      PACKAGE/dist/release/VERSION/. Running it again resumes the run saved
      there. --new sets that folder aside as VERSION-run-ID and starts over,
      for a fix that a rerun of the saved run cannot pick up.
  install PACKAGE --candidate VERSION [--prefix DIR] [--with NAME]
      Install this host's target from that candidate into DIR/bin, default
      ~/.local/bin, after checking its signature against the trusted keys in
      the environment or .env. --with adds one of the product's optional
      executables (repeatable); those already installed there are updated.
  publish PACKAGE VERSION
      Publish that same candidate: dispatch the release workflow with its
      run as candidate_run and wait for the GitHub release.
  admit PACKAGE VERSION --commit SHA --run ID --head SHA
      In the release workflow: confirm run ID is a candidate of VERSION
      dispatched from a main containing SHA, which is on main at --head.`;

export async function main(argv, { root = ROOT, github = defaultGithub, env = process.env, log = console.log } = {}) {
  const { values, positionals } = parseArgs({
    args: argv,
    allowPositionals: true,
    options: {
      ...PRODUCT_OPTIONS,
      run: { type: 'string' },
      new: { type: 'boolean' },
      candidate: { type: 'string' },
      prefix: { type: 'string' },
      with: { type: 'string', multiple: true },
      commit: { type: 'string' },
      head: { type: 'string' },
      help: { type: 'boolean', short: 'h' },
    },
  });
  const [command, spec, version] = positionals;
  if (values.help || !command) {
    log(USAGE);
    return;
  }
  if (!['candidate', 'install', 'publish', 'admit'].includes(command)) {
    throw new Error(`Unknown command ${command}.\n\n${USAGE}`);
  }
  if (!spec) throw new Error(`${command} needs a package.\n\n${USAGE}`);
  const product = loadProduct(root, spec, values);
  if (product.name === 'testrun' && ['candidate', 'publish'].includes(command)) {
    throw new Error('Dispatch ci-testrun.yml, then cd-testrun.yml with version, commit and ci_run.');
  }
  switch (command) {
    case 'candidate':
      await fetchCandidate({
        product, version, github, log, commit: values.commit, fresh: values.new,
        runId: values.run === undefined ? undefined : checkRunId(values.run),
      });
      return;
    case 'install':
      if (!values.candidate || version) throw new Error(`install takes --candidate VERSION.\n\n${USAGE}`);
      checkVersion(values.candidate);
      await installCandidate({
        product, version: values.candidate, root, env, log, extras: values.with,
        prefix: values.prefix && path.resolve(values.prefix),
      });
      return;
    case 'publish':
      publish({ product, version, github, log });
      return;
    case 'admit':
      admitCandidate({ product, version, github, commit: values.commit, head: values.head, runId: checkRunId(values.run) });
      log(`Run ${values.run} is the ${product.title} ${version} candidate for ${values.commit}.`);
  }
}

/** Publishes the saved candidate run for `version` and waits for the release. */
export function publish({ product, version, github, log }) {
  checkVersion(version);
  const work = workDirectory(product, version);
  const state = readState(work);
  if (!state) {
    throw new Error(`No ${product.title} ${version} candidate in ${work}. Build, install and test one first.`);
  }
  const repo = product.repository;
  const id = github.dispatch(product.workflow, { version, commit: state.commit, candidate_run: String(state.run) }, repo);
  log(`Publishing candidate run ${state.run} as ${product.title} ${version} in run ${id}.`);
  const result = github.watch(id, repo);
  if (result.conclusion !== 'success') throw new Error('Publication failed in run ' + id);
  const release = github.api(`releases/tags/${product.name}/v${version}`, repo);
  if (release.draft || release.prerelease || release.target_commitish !== state.commit) {
    throw new Error(`${product.name}/v${version} is not a published release of ${state.commit}.`);
  }
  log(`Published ${release.html_url}`);
}

if (process.argv[1] && path.resolve(process.argv[1]) === fileURLToPath(import.meta.url)) {
  main(process.argv.slice(2)).catch(error => {
    console.error(`error: ${error.message}`);
    process.exitCode = 1;
  });
}
