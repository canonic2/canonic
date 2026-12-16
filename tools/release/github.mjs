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

// Keep a single low-frequency observer per run. A failed API request never
// causes a second immediate status read.
export function pollDelay(headers, now = Date.now()) {
  const retry = Number(headers.get('retry-after')) * 1000;
  const reset = Number(headers.get('x-ratelimit-reset')) * 1000 - now + 1000;
  return Math.max(30000, retry || 0, headers.get('x-ratelimit-remaining') === '0' ? reset || 60000 : 0);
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
  /** Observe one run, without a job-list request per poll. */
  watch(id, repository) {
    for (;;) {
      const result = spawnSync('gh', ['api', '--include', 'repos/' + repository + '/actions/runs/' + id],
        { encoding: 'utf8' });
      if (result.error) throw result.error;
      const [head, ...body] = result.stdout.split(/\r?\n\r?\n/);
      const headers = new Headers(head.split(/\r?\n/).slice(1).filter(Boolean).map(line => {
        const index = line.indexOf(':');
        return [line.slice(0, index), line.slice(index + 1).trim()];
      }));
      if (result.status === 0) {
        const run = JSON.parse(body.join('\n'));
        if (run.status === 'completed') return run;
      } else if (!headers.has('retry-after') && headers.get('x-ratelimit-remaining') !== '0' &&
                 !/^HTTP\/\S+ 429/.test(head)) {
        throw new Error('Cannot monitor run ' + id + ': ' + result.stderr.trim());
      }
      Atomics.wait(new Int32Array(new SharedArrayBuffer(4)), 0, 0, pollDelay(headers));
    }
  },
  download(id, pattern, directory, repository) {
    gh(['run', 'download', String(id), '--pattern', pattern, '--dir', directory, '--repo', repository], { inherit: true });
  },
};
