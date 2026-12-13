export function configuredPublisher(value?: string): string;
export function hasVendorSignature(file: string): boolean;
export function verifySigned(file: string, publisherId: string): void;
export function signFiles(files: string[]): Promise<{ publisherId: string }>;
