// The GitHub CLI calls the release tooling makes, each for an explicit
// OWNER/NAME repository. Tests replace this object.

import { spawnSync } from 'node:child_process';

function gh(args, { input, inherit = false } = {}) {
  const result = spawnSync('gh', args, {
    input,
    encoding: 'utf8',
    stdio: [input === undefined ? 'ignore' : 'pipe', inherit ? 'inherit' : 'pipe', inherit ? 'inherit' : 'pipe'],
    maxBuffer: 64 * 1024 * 1024,
  });
  if (result.error) throw new Error(`Cannot run gh: ${result.error.message}. Install the GitHub CLI and log in.`);
  if (result.status !== 0) {
    const detail = (result.stderr ?? '').trim().slice(0, 500);
    throw new Error(`gh ${args.slice(0, 2).join(' ')} failed${detail ? `: ${detail}` : ''}`);
  }
  return result.stdout ?? '';
}

export const github = {
  api(path, repository) {
    return JSON.parse(gh(['api', `repos/${repository}/${path}`]));
  },
  /** Starts a workflow_dispatch run on main and returns its run ID. */
  dispatch(workflow, inputs, repository) {
    const body = JSON.stringify({ ref: 'main', inputs });
    const reply = JSON.parse(gh([
      'api', '--method', 'POST', '-H', 'X-GitHub-Api-Version: 2026-03-10',
      `repos/${repository}/actions/workflows/${workflow}/dispatches`, '--input', '-',
    ], { input: body }));
    if (!Number.isSafeInteger(reply.workflow_run_id)) throw new Error('GitHub did not return the dispatched run.');
    return reply.workflow_run_id;
  },
  /** Waits for a run to finish, streaming its progress to the terminal. */
  watch(id, repository) {
    gh(['run', 'watch', String(id), '--exit-status', '--repo', repository], { inherit: true });
  },
  download(id, pattern, directory, repository) {
    gh(['run', 'download', String(id), '--pattern', pattern, '--dir', directory, '--repo', repository], { inherit: true });
  },
};
