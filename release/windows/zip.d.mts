export function windowsPackageRoot(product: string, version: string, target: string): string;
export function writeZip(folder: string, root: string, file: string): void;
export function extractZip(file: string, destination: string, limits?: { entries: number; bytes: number }): void;
