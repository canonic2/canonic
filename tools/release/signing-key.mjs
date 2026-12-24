import { spawnSync } from 'node:child_process';
import { createPrivateKey } from 'node:crypto';
import { readFileSync } from 'node:fs';

/** Only a signing operation may resolve a private key. Never forward CLI output on failure. */
export function signingKey(file, reference, account) {
  if (file && reference) throw new Error('Choose either a signing key file or a 1Password reference.');
  if (file) return createPrivateKey(readFileSync(file));
  if (!/^op:\/\/[^/?#\r\n]+\/[^/?#\r\n]+\/[^/?#\r\n]+$/.test(reference ?? '')) {
    throw new Error('Expected an op://vault/item/filename signing key reference.');
  }
  const args = ['read', ...(account ? ['--account', account] : []), reference];
  const { status, stdout, error } = spawnSync('op', args, {
    stdio: ['ignore', 'pipe', 'ignore'], maxBuffer: 64 * 1024, timeout: 60_000, killSignal: 'SIGKILL', windowsHide: true,
  });
  try {
    if (error?.code === 'ETIMEDOUT') throw new Error('Signing key lookup timed out. Unlock 1Password and retry.');
    if (error || status !== 0 || !stdout?.length) throw new Error('Cannot read the signing key from 1Password.');
    return createPrivateKey(stdout);
  } finally {
    stdout?.fill(0);
  }
}
