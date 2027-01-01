export interface ReleaseRecord {
  product: string;
  version: string;
  target: string;
  file: string;
  sha256: string;
}

export function defaultReleaseKey(root: string): string;
export function resolveReleaseKey(root: string, configuredKey?: string): string;
export function releaseManifest(record: ReleaseRecord): Buffer;
export function verifyRelease(record: ReleaseRecord, pin: string, signature?: Buffer): void;
export function signRelease(
  record: ReleaseRecord,
  pin: string,
  privateKeyPath?: string,
  options?: { reference?: string; account?: string; privateKeyPem?: string },
): void;
