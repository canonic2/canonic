// ELF admission: architecture and type checks, readelf report parsing, the
// glibc ceiling and the runtime library closure of an extracted package.
import { createHash } from "node:crypto";
import { createReadStream, openSync, readSync, closeSync, readdirSync } from "node:fs";
import { basename, join } from "node:path";

export const BASE_IMAGE =
  "docker.io/library/ubuntu@sha256:b000e69a50ff940390233025e7a337fb8469b509e2334fa4d018ac30f3e18cdb";
export const GLIBC_CEILING = "2.35";
const GLIBC_LIMIT = GLIBC_CEILING.split(".").map(Number);

export type Architecture = "x64" | "arm64";

/** ELF machine number and program loader of each release architecture. */
export const TARGETS: Record<Architecture, { machine: number; interpreter: string }> = {
  x64: { machine: 62, interpreter: "/lib64/ld-linux-x86-64.so.2" },
  arm64: { machine: 183, interpreter: "/lib/ld-linux-aarch64.so.1" },
};

/** Libraries the target system supplies; packages may need nothing else outside themselves. */
const SYSTEM_LIBRARIES = [
  "libc.so.6", "libm.so.6", "libdl.so.2", "libpthread.so.0", "librt.so.1",
  "libresolv.so.2", "libutil.so.1", "libgcc_s.so.1", "libstdc++.so.6", "libatomic.so.1",
];

export interface ElfRecord {
  interpreter: string | null;
  needed: string[];
  symbol_versions: string[];
  weak_symbol_versions: string[];
  soname: string | null;
}

export type ElfFile = ElfRecord & { sha256: string };

/** Refuses a glibc symbol version above the release ceiling. */
export function requireGlibc(version: string): void {
  const parts = version.split(".").map(Number);
  for (let index = 0; index < parts.length; index += 1) {
    if (index === GLIBC_LIMIT.length || parts[index] > GLIBC_LIMIT[index]) {
      throw new Error(`glibc ${version} exceeds the release ceiling ${GLIBC_CEILING}`);
    }
    if (parts[index] < GLIBC_LIMIT[index]) return;
  }
}

const ELF64_LE_PREFIX = Buffer.from("\x7fELF\x02\x01", "latin1");
const ELF_MAGIC = ELF64_LE_PREFIX.subarray(0, 4);

/**
 * The ELF type of a file's first 64 bytes: 2 executable, 3 shared object, or
 * null for a file that is not ELF. Refuses other architectures and types.
 */
export function elfKind(header: Buffer, name: string, machine: number): number | null {
  if (!header.subarray(0, 4).equals(ELF_MAGIC)) return null;
  if (
    header.length !== 64 ||
    !header.subarray(0, 6).equals(ELF64_LE_PREFIX) ||
    header.readUInt16LE(18) !== machine
  ) {
    throw new Error(`${name}: wrong ELF architecture or header`);
  }
  const kind = header.readUInt16LE(16);
  if (kind !== 2 && kind !== 3) {
    throw new Error(`${name}: expected an ELF executable or shared library`);
  }
  return kind;
}

/**
 * The loader, libraries, search paths and glibc versions a
 * `readelf --wide --program-headers --dynamic --version-info` report requires.
 */
export function elfRequirements(report: string, interpreter: string): ElfRecord {
  const loader = /Requesting program interpreter:\s*([^\]]+)\]/.exec(report)?.[1] ?? null;
  if (loader !== null && loader !== interpreter) {
    throw new Error(`Unexpected ELF interpreter ${loader}`);
  }
  const needed = new Set<string>();
  for (const [, library] of report.matchAll(/\(NEEDED\).*?\[([^\]]+)\]/g)) needed.add(library);
  const soname = /\(SONAME\).*?\[([^\]]+)\]/.exec(report)?.[1] ?? null;
  for (const search of report.matchAll(/\((?:RUNPATH|RPATH)\).*?\[([^\]]*)\]/g)) {
    for (const entry of search[1].split(":")) {
      if (!/^\$(?:ORIGIN|\{ORIGIN\})(?:\/[A-Za-z0-9_.+-]+)*$/.test(entry)) {
        throw new Error(`Unsupported library search path ${JSON.stringify(entry)}`);
      }
    }
  }
  const versions = new Set<string>();
  const weak = new Set<string>();
  const needs = /^Version needs section /m.exec(report);
  if (needs) {
    const section = report.slice(needs.index + needs[0].length).split("\n\n", 1)[0];
    for (const [, name, flags] of section.matchAll(/\bName:\s+(\S+)\s+Flags:\s+(.+?)\s+Version:/g)) {
      if (name.startsWith("GLIBC_")) {
        const version = /^GLIBC_(\d+(?:\.\d+)+)$/.exec(name);
        if (!version) throw new Error(`Unsupported glibc ABI requirement ${name}`);
        requireGlibc(version[1]);
      }
      versions.add(name);
      if (flags.toLowerCase().includes("weak")) weak.add(name);
    }
  }
  return {
    interpreter: loader,
    needed: [...needed].sort(),
    symbol_versions: [...versions].sort(),
    weak_symbol_versions: [...weak].sort(),
    soname,
  };
}

/** Refuses a library an ELF file needs that neither the system nor the package provides. */
export function checkLibraryClosure(files: Record<string, ElfRecord>, interpreter: string): void {
  const providers = new Set([...SYSTEM_LIBRARIES, basename(interpreter)]);
  for (const [name, row] of Object.entries(files)) providers.add(row.soname ?? basename(name));
  for (const [name, row] of Object.entries(files)) {
    const missing = row.needed.filter((library) => !providers.has(library));
    if (missing.length > 0) {
      throw new Error(`${name}: undeclared runtime libraries ${missing.join(", ")}`);
    }
  }
}

/** Every regular file below `root`, as slash-separated relative paths in path-component order. */
function filesBelow(root: string): string[] {
  const found: string[] = [];
  const walk = (relative: string): void => {
    const entries = readdirSync(join(root, relative), { withFileTypes: true });
    entries.sort((left, right) => (left.name < right.name ? -1 : left.name > right.name ? 1 : 0));
    for (const entry of entries) {
      const child = relative ? `${relative}/${entry.name}` : entry.name;
      if (entry.isDirectory()) walk(child);
      else if (entry.isFile()) found.push(child);
    }
  };
  walk("");
  return found;
}

function readHeader(path: string): Buffer {
  const header = Buffer.alloc(64);
  const descriptor = openSync(path, "r");
  try {
    return header.subarray(0, readSync(descriptor, header, 0, 64, 0));
  } finally {
    closeSync(descriptor);
  }
}

export async function digest(path: string): Promise<string> {
  const hash = createHash("sha256");
  for await (const chunk of createReadStream(path)) hash.update(chunk);
  return hash.digest("hex");
}

/**
 * Every ELF file below `root` with its requirements and digest, refusing a
 * wrong architecture, a glibc above the ceiling or an undeclared library.
 */
export async function auditTree(
  root: string,
  target: Architecture,
  readelf: (path: string) => string,
): Promise<Record<string, ElfFile>> {
  const { machine, interpreter } = TARGETS[target];
  // Archive paths are keys: no prototype, so a file named `__proto__` is an ordinary entry.
  const found: Record<string, ElfFile> = Object.create(null);
  for (const name of filesBelow(root)) {
    const path = join(root, name);
    if (elfKind(readHeader(path), basename(name), machine) === null) continue;
    let record: ElfRecord;
    try {
      record = elfRequirements(readelf(path), interpreter);
    } catch (error) {
      throw new Error(`${name}: ${(error as Error).message}`, { cause: error });
    }
    found[name] = { ...record, sha256: await digest(path) };
  }
  if (Object.keys(found).length === 0) throw new Error("Package contains no Linux ELF executable");
  checkLibraryClosure(found, interpreter);
  return found;
}
