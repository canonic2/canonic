export function configuredFingerprint(value?: string): string;
export function verifyReleaseCode(file: string, fingerprint?: string, options?: { deep?: boolean }): void;
export function hasVendorSignature(file: string, options?: { deep?: boolean }): boolean;
export function verifyStaple(app: string): void;
export function withReleaseSigning<T>(callback: (signer: {
  fingerprint: string;
  withKeychain: (callback: (sign: (file: string, entitlements?: string) => void) => void) => Promise<void>;
  notarize: (payload: string, app?: string) => Promise<string>;
}) => Promise<T>): Promise<T>;
