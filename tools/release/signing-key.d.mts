import type { KeyObject } from 'node:crypto';

export function signingKey(file?: string, reference?: string, account?: string, privateKeyPem?: string): KeyObject;
