// One independently verifiable manifest per target. All fields are ASCII,
// separated by LF, including a final LF. The detached signature is binary.
import { createPublicKey, sign, verify } from 'node:crypto';
import fs from 'node:fs';
import path from 'node:path';
import { checkVersion, digest } from './candidate.mjs';
import { signingKey } from './signing-key.mjs';

export function releaseManifest({ product, version, target, file, sha256 }) {
  checkVersion(version);
  const name = path.basename(file);
  if (![product, target, name].every(field => /^[a-zA-Z0-9][a-zA-Z0-9._-]*$/.test(field)) ||
      !/^[0-9a-f]{64}$/.test(sha256)) throw new Error('Invalid release manifest fields.');
  return Buffer.from(['canonic-release-v1', product, version, target, name, sha256, ''].join('\n'));
}

function verifyBytes(bytes, signature, pin) {
  const key = createPublicKey(fs.readFileSync(pin));
  if (key.asymmetricKeyType !== 'ml-dsa-65' || signature.length !== 3309 ||
      !verify(null, bytes, key, signature)) throw new Error('Invalid ML-DSA-65 release signature.');
}

export function verifyRelease(record, pin) {
  const file = record.file + '.ml-dsa-65.sig';
  if (fs.statSync(file).size !== 3309) throw new Error('Invalid ML-DSA-65 signature size.');
  verifyBytes(releaseManifest(record), fs.readFileSync(file), pin);
}

export function signRelease(record, pin, privateKeyPath, { reference, account } = {}) {
  const bytes = releaseManifest(record);
  if (!pin) throw new Error('Set CANONIC_RELEASE_ML_DSA_PUBLIC_KEY to the reviewed public key.');
  const key = signingKey(privateKeyPath, reference, account);
  if (key.asymmetricKeyType !== 'ml-dsa-65') throw new Error('Expected ML-DSA-65 signing key.');
  if (!createPublicKey(key).equals(createPublicKey(fs.readFileSync(pin)))) {
    throw new Error('Release signing key differs from the reviewed ML-DSA-65 pin.');
  }
  const signature = sign(null, bytes, key);
  verifyBytes(bytes, signature, pin);
  fs.writeFileSync(record.file + '.ml-dsa-65.sig', signature, { flag: 'wx' });
}

if (import.meta.main) {
  const [action, product, version, target, file, sha256, ...extra] = process.argv.slice(2);
  if (!['sign', 'verify'].includes(action) || !sha256 || extra.length) {
    throw new Error('Usage: manifest.mjs sign|verify PRODUCT VERSION TARGET FILE REVIEWED_SHA256');
  }
  if (await digest(file) !== sha256) throw new Error('Release digest differs from reviewed SHA-256.');
  const record = { product, version, target, file, sha256 };
  const pin = process.env.CANONIC_RELEASE_ML_DSA_PUBLIC_KEY;
  if (action === 'sign') signRelease(record, pin, process.env.CANONIC_RELEASE_ML_DSA_PRIVATE_KEY, {
    reference: process.env.CANONIC_RELEASE_ML_DSA_PRIVATE_KEY_REF,
    account: process.env.CANONIC_ML_DSA_OP_ACCOUNT,
  });
  verifyRelease(record, pin);
}
