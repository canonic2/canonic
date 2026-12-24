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

// GitHub can answer 404 for a run it has just started. Every followed run was
// dispatched or read before, so a few of these in a row mean "not visible yet".
const MISSING_READS = 5;

const sleep = delay => Atomics.wait(new Int32Array(new SharedArrayBuffer(4)), 0, 0, delay);

/** Reads run `id` until it completes, and returns it. */
export function followRun(id, { read, wait = sleep }) {
  let missing = 0;
  for (;;) {
    const { ok, head, headers, body, error } = read();
    missing = /^HTTP\/\S+ 404/.test(head) ? missing + 1 : 0;
    if (ok) {
      const run = JSON.parse(body);
      if (run.status === 'completed') return run;
    } else if ((missing === 0 || missing >= MISSING_READS) && !headers.has('retry-after') &&
               headers.get('x-ratelimit-remaining') !== '0' && !/^HTTP\/\S+ 429/.test(head)) {
      throw new Error(`Cannot monitor run ${id}: ${error}`);
    }
    wait(pollDelay(headers));
  }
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
  /** Follows one run to completion, without a job-list request per poll. */
  watch(id, repository) {
    return followRun(id, {
      read() {
        const result = spawnSync('gh', ['api', '--include', `repos/${repository}/actions/runs/${id}`],
          { encoding: 'utf8' });
        if (result.error) throw result.error;
        const [head, ...body] = result.stdout.split(/\r?\n\r?\n/);
        const headers = new Headers(head.split(/\r?\n/).slice(1).filter(Boolean).map(line => {
          const index = line.indexOf(':');
          return [line.slice(0, index), line.slice(index + 1).trim()];
        }));
        return { ok: result.status === 0, head, headers, body: body.join('\n'), error: result.stderr.trim() };
      },
    });
  },
  /**
   * The verified build provenance of `file` from `repository`'s main: for
   * each attestation, its signing certificate and the files it covers.
   */
  attestations(file, repository) {
    return JSON.parse(gh([
      'attestation', 'verify', file, '--repo', repository, '--source-ref', 'refs/heads/main', '--format', 'json',
    ])).map(({ verificationResult: { signature, statement } }) =>
      ({ certificate: signature.certificate, subjects: statement.subject }));
  },
  download(id, pattern, directory, repository) {
    gh(['run', 'download', String(id), '--pattern', pattern, '--dir', directory, '--repo', repository], { inherit: true });
  },
};
