// Build provenance of downloaded candidates. The records beside an archive
// only prove that the files agree with each other; the attestation GitHub
// signed during the run proves which run produced them.

import fs from 'node:fs';
import path from 'node:path';

import { digest } from './candidate.mjs';

/**
 * Refuses the target folder holding `archive` unless one attestation from
 * `run` of the product's release workflow on main covers every file in it.
 * That includes candidate.json, which names the commit the run built: the
 * certificate's own commit is the main tip the run was dispatched from.
 */
export async function verifyProvenance(archive, { product, run, github }) {
  const repository = `https://github.com/${product.repository}`;
  const workflow = `${repository}/.github/workflows/${product.workflow}@refs/heads/main`;
  const attested = github.attestations(archive, product.repository).filter(({ certificate }) =>
    certificate.buildConfigURI === workflow &&
    certificate.runInvocationURI?.startsWith(`${repository}/actions/runs/${run}/attempts/`));
  if (!attested.length) {
    throw new Error(`${path.basename(archive)} was not built by ${product.workflow} run ${run}.`);
  }
  const folder = path.dirname(archive);
  // The signing job adds this signature after the files are attested.
  const files = fs.readdirSync(folder).filter(file => file !== `${path.basename(archive)}.ml-dsa-65.sig`);
  const digests = await Promise.all(files.map(file => digest(path.join(folder, file))));
  const uncovered = attested.map(({ subjects }) => files.filter((file, index) =>
    !subjects.some(subject => subject.name === file && subject.digest.sha256 === digests[index])));
  if (uncovered.every(rest => rest.length)) {
    const [fewest] = uncovered.sort((a, b) => a.length - b.length);
    throw new Error(`${product.workflow} run ${run} did not attest ${fewest.join(', ')} in ${folder}.`);
  }
}
