// One independently verifiable manifest per target. All fields are ASCII,
// separated by LF, including a final LF. The detached signature is binary.
import { createPublicKey, sign, verify } from 'node:crypto';
import fs from 'node:fs';
import path from 'node:path';
import { fileURLToPath } from 'node:url';
import { checkVersion, digest } from './candidate.mjs';
import { archiveName, loadProduct } from './product.mjs';
import { signingKey } from './signing-key.mjs';

export function defaultReleaseKey(root) {
  return path.join(root, 'tools/release/software-release-ml-dsa-65.pub.pem');
}

function loadReleaseKey(file) {
  let key;
  try {
    key = createPublicKey(fs.readFileSync(file));
  } catch (error) {
    throw new Error(`Cannot load ML-DSA-65 release public key ${file}: ${error.message}`);
  }
  if (key.asymmetricKeyType !== 'ml-dsa-65') {
    throw new Error(`Expected an ML-DSA-65 release public key in ${file}.`);
  }
  return key;
}

/**
 * Returns the committed release public key path under `root`. When
 * `configuredKey` is set, requires that file to be readable and match the
 * committed key.
 */
export function resolveReleaseKey(root, configuredKey = '') {
  const committed = defaultReleaseKey(root);
  if (!configuredKey) return committed;
  const committedKey = loadReleaseKey(committed);
  const supplied = path.resolve(root, configuredKey);
  const suppliedKey = loadReleaseKey(supplied);
  if (!suppliedKey.equals(committedKey)) {
    throw new Error(
      `CANONIC_RELEASE_ML_DSA_PUBLIC_KEY (${supplied}) does not match the committed release public key (${committed}).`
    );
  }
  return committed;
}

export function releaseManifest({ product, version, target, file, sha256 }) {
  checkVersion(version);
  const name = path.basename(file);
  if (![product, target, name].every(field => /^[a-zA-Z0-9][a-zA-Z0-9._-]*$/.test(field)) ||
      !/^[0-9a-f]{64}$/.test(sha256)) throw new Error('Invalid release manifest fields.');
  return Buffer.from(['canonic-release-v1', product, version, target, name, sha256, ''].join('\n'));
}

function verifyBytes(bytes, signature, pin) {
  const key = loadReleaseKey(pin);
  if (signature.length !== 3309 || !verify(null, bytes, key, signature)) {
    throw new Error('Invalid ML-DSA-65 release signature.');
  }
}

export function verifyRelease(record, pin, signature) {
  if (signature === undefined) {
    const file = record.file + '.ml-dsa-65.sig';
    const stat = fs.statSync(file, { throwIfNoEntry: false });
    if (!stat?.isFile()) {
      throw new Error(
        `Missing ML-DSA-65 release signature ${file} for ${record.product} ${record.version} (${record.target}). ` +
        `CI/CD release candidate signing must attach ${path.basename(file)} before installation or publication.`
      );
    }
    if (stat.size !== 3309) throw new Error('Invalid ML-DSA-65 signature size.');
    signature = fs.readFileSync(file);
  }
  verifyBytes(releaseManifest(record), signature, pin);
}

export function signRelease(record, pin, privateKeyPath, { reference, account, privateKeyPem } = {}) {
  const bytes = releaseManifest(record);
  if (!pin) throw new Error('Set CANONIC_RELEASE_ML_DSA_PUBLIC_KEY to the reviewed public key.');
  const key = signingKey(privateKeyPath, reference, account, privateKeyPem);
  if (key.asymmetricKeyType !== 'ml-dsa-65') throw new Error('Expected ML-DSA-65 signing key.');
  if (!createPublicKey(key).equals(loadReleaseKey(pin))) {
    throw new Error('Release signing key differs from the reviewed ML-DSA-65 pin.');
  }
  const signature = sign(null, bytes, key);
  verifyBytes(bytes, signature, pin);
  fs.writeFileSync(record.file + '.ml-dsa-65.sig', signature, { flag: 'wx' });
}

async function candidateRecord(root, productName, version, target, folder) {
  const product = loadProduct(root, productName);
  checkVersion(version);
  if (!product.targets.includes(target)) throw new Error(`Unsupported ${product.title} release target ${target}.`);
  const name = archiveName(product.name, version, target);
  const file = path.join(folder, name);
  const sha256 = await digest(file);
  const record = JSON.parse(fs.readFileSync(path.join(folder, 'candidate.json'), 'utf8'));
  if (record.version !== version || record.target !== target || !/^[a-f0-9]{40}$/.test(record.commit ?? '') ||
      record.archive !== name || record.sha256 !== sha256) {
    throw new Error(`${name} does not match its CI candidate record.`);
  }
  const checksum = fs.readFileSync(path.join(folder, `${name}.sha256`), 'utf8').trim();
  if (checksum !== `${sha256}  ${name}`) throw new Error(`The CI checksum does not match ${name}.`);
  return { product: product.name, version, target, file, sha256 };
}

if (import.meta.main) {
  const [action, product, version, target, file, sha256, ...extra] = process.argv.slice(2);
  const root = path.resolve(path.dirname(fileURLToPath(import.meta.url)), '../..');
  const candidatePin = defaultReleaseKey(root);
  if (action === 'verify-candidate-all') {
    if (!product || !version || !target || file || extra.length) {
      throw new Error('Usage: manifest.mjs verify-candidate-all PRODUCT VERSION ARTIFACTS_DIR');
    }
    const release = loadProduct(root, product);
    for (const releaseTarget of release.targets) {
      const folder = path.join(target, `${release.name}-${releaseTarget}`);
      verifyRelease(await candidateRecord(root, product, version, releaseTarget, folder), candidatePin);
    }
    process.stdout.write(`Verified ML-DSA-65 signatures for all ${release.title} candidate archives.\n`);
  } else if (['sign-candidate', 'verify-candidate'].includes(action)) {
    if (!product || !version || !target || !file || extra.length) {
      throw new Error('Usage: manifest.mjs sign-candidate|verify-candidate PRODUCT VERSION TARGET FOLDER');
    }
    const record = await candidateRecord(root, product, version, target, file);
    if (action === 'sign-candidate') {
      signRelease(record, candidatePin, process.env.CANONIC_RELEASE_ML_DSA_PRIVATE_KEY, {
        reference: process.env.CANONIC_RELEASE_ML_DSA_PRIVATE_KEY_REF,
        account: process.env.CANONIC_ML_DSA_OP_ACCOUNT,
        privateKeyPem: process.env.CANONIC_RELEASE_ML_DSA_PRIVATE_KEY_PEM,
      });
    }
    verifyRelease(record, candidatePin);
    process.stdout.write(`Verified ML-DSA-65 signature for ${path.basename(record.file)}.\n`);
  } else if (['sign', 'verify'].includes(action) && sha256 && !extra.length) {
    if (await digest(file) !== sha256) throw new Error('Release digest differs from reviewed SHA-256.');
    const record = { product, version, target, file, sha256 };
    const pin = process.env.CANONIC_RELEASE_ML_DSA_PUBLIC_KEY?.trim() || candidatePin;
    if (action === 'sign') signRelease(record, pin, process.env.CANONIC_RELEASE_ML_DSA_PRIVATE_KEY, {
      reference: process.env.CANONIC_RELEASE_ML_DSA_PRIVATE_KEY_REF,
      account: process.env.CANONIC_ML_DSA_OP_ACCOUNT,
      privateKeyPem: process.env.CANONIC_RELEASE_ML_DSA_PRIVATE_KEY_PEM,
    });
    verifyRelease(record, pin);
  } else {
    throw new Error([
      'Usage: manifest.mjs sign|verify PRODUCT VERSION TARGET FILE REVIEWED_SHA256',
      '       manifest.mjs sign-candidate|verify-candidate PRODUCT VERSION TARGET FOLDER',
      '       manifest.mjs verify-candidate-all PRODUCT VERSION ARTIFACTS_DIR',
    ].join('\n'));
  }
}
