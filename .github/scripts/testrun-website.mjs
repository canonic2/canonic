import { setTimeout as sleep } from 'node:timers/promises';
import { pollDelay } from '../../tools/release/github.mjs';

const { RELEASE_VERSION: version, RELEASE_COMMIT: commit, WEBSITE_REPOSITORY: site,
  WEBSITE_WORKFLOW: workflow, WEBSITE_TOKEN: token, GH_TOKEN, GITHUB_REPOSITORY, GITHUB_RUN_ID } = process.env;
const tag = 'testrun/v' + version;

async function api(repo, credential, endpoint, body) {
  const response = await fetch('https://api.github.com/repos/' + repo + '/' + endpoint, {
    method: body ? 'POST' : 'GET',
    headers: { Authorization: 'Bearer ' + credential, 'X-GitHub-Api-Version': '2026-03-10',
      'Content-Type': 'application/json' },
    body: body && JSON.stringify(body),
    signal: AbortSignal.timeout(30000),
  });
  if (!body && (response.status === 429 || (response.status === 403 &&
      (response.headers.has('retry-after') || response.headers.get('x-ratelimit-remaining') === '0')))) {
    await sleep(pollDelay(response.headers));
    return api(repo, credential, endpoint);
  }
  if (!response.ok) throw new Error('GitHub returned HTTP ' + response.status + ' during site deployment');
  return { data: await response.json(), delay: pollDelay(response.headers) };
}

async function live() {
  const page = await fetch('https://canonic.sh/testrun/install/?release=' + GITHUB_RUN_ID,
    { signal: AbortSignal.timeout(15000), cache: 'no-store' });
  return page.ok && (await page.text()).includes('data-testrun-release="' + version + '"');
}

const { data: release } = await api(GITHUB_REPOSITORY, GH_TOKEN, 'releases/tags/' + tag);
if (release.draft || release.prerelease || release.tag_name !== tag || release.target_commitish !== commit) {
  throw new Error('Expected the published stable release at the prepared commit');
}
if (!await live()) {
  if (!site || !token || !workflow) throw new Error('Configure deployment secrets in website-release');
  const dispatch = await api(site, token, 'actions/workflows/' + encodeURIComponent(workflow) + '/dispatches',
    { ref: 'main', inputs: { testrun_tag: tag } });
  const id = dispatch.data.workflow_run_id;
  if (!Number.isSafeInteger(id)) throw new Error('Missing deployment run ID');
  console.log('Waiting for website deployment');
  let delay = dispatch.delay;
  for (;;) {
    await sleep(delay);
    const run = await api(site, token, 'actions/runs/' + id);
    delay = run.delay;
    if (run.data.status !== 'completed') continue;
    if (run.data.conclusion !== 'success') throw new Error('Website deployment failed');
    break;
  }
  if (!await live()) throw new Error('Live Testrun release marker does not match ' + tag);
}
console.log('Verified ' + tag + ' on the live install page');
