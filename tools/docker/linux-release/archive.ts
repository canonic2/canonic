// Bounded extraction of release archives (gzip tar and zip) into a fresh
// staging folder, admitting only regular files and directories.
import { createReadStream, mkdirSync } from "node:fs";
import { chmod, open } from "node:fs/promises";
import type { FileHandle } from "node:fs/promises";
import { dirname, join } from "node:path";
import { Readable } from "node:stream";
import { pipeline } from "node:stream/promises";
import { createGunzip, createInflateRaw, crc32 } from "node:zlib";

/** Upper bounds for one pax or GNU long-name header's data, and for all of them in one archive. */
const MAX_METADATA_BYTES = 1024 * 1024;
const MAX_TOTAL_METADATA_BYTES = 16 * 1024 * 1024;
const LIMIT_MESSAGE = "Linux release archive exceeds extraction limits";

export interface Limits {
  entries: number;
  bytes: number;
}

const DEFAULT_LIMITS: Limits = { entries: 20_000, bytes: 2 * 1024 * 1024 * 1024 };

/**
 * Archive member admission: each name must be a new relative path without
 * `..` or backslashes, and members stay within the entry and size limits.
 * Names normalize like POSIX paths: empty and `.` components are dropped.
 */
export class Admission {
  #seen = new Set<string>();
  #size = 0;
  #limits: Limits;

  constructor(limits: Limits = DEFAULT_LIMITS) {
    this.#limits = limits;
  }

  /** The member's path components, or an error for a refused member. */
  admit(name: string, length: number): string[] {
    const parts = name.split("/").filter((part) => part !== "" && part !== ".");
    const key = parts.join("/");
    if (name.startsWith("/") || parts.length === 0 || parts.includes("..") || name.includes("\\") || this.#seen.has(key)) {
      throw new Error(`Invalid or duplicate archive member ${JSON.stringify(name)}`);
    }
    this.#seen.add(key);
    this.#size += length;
    if (this.#seen.size > this.#limits.entries || this.#size > this.#limits.bytes) {
      throw new Error(LIMIT_MESSAGE);
    }
    return parts;
  }
}

/** Reads exact byte counts from a stream of chunks. */
class ByteReader {
  #iterator: AsyncIterator<Buffer>;
  #pending: Buffer = Buffer.alloc(0);

  constructor(stream: Readable) {
    this.#iterator = stream[Symbol.asyncIterator]();
  }

  async #fill(length: number): Promise<boolean> {
    while (this.#pending.length < length) {
      const next = await this.#iterator.next();
      if (next.done) return false;
      this.#pending = this.#pending.length === 0 ? next.value : Buffer.concat([this.#pending, next.value]);
    }
    return true;
  }

  /** Exactly `length` bytes, or null at a clean end of stream. */
  async read(length: number): Promise<Buffer | null> {
    if (!(await this.#fill(length))) {
      if (this.#pending.length === 0) return null;
      throw new Error("Unexpected end of tar archive");
    }
    const value = this.#pending.subarray(0, length);
    this.#pending = this.#pending.subarray(length);
    return value;
  }

  /** Passes the next `length` bytes to `sink` in chunks. */
  async copy(length: number, sink: (chunk: Buffer) => Promise<void>): Promise<void> {
    let left = length;
    while (left > 0) {
      if (this.#pending.length === 0 && !(await this.#fill(1))) {
        throw new Error("Unexpected end of tar archive");
      }
      const chunk = this.#pending.subarray(0, Math.min(left, this.#pending.length));
      this.#pending = this.#pending.subarray(chunk.length);
      left -= chunk.length;
      await sink(chunk);
    }
  }

  async close(): Promise<void> {
    await this.#iterator.return?.();
  }
}

/** A NUL-terminated string field. */
const text = (field: Buffer, encoding: BufferEncoding = "utf8"): string => {
  const end = field.indexOf(0);
  return field.subarray(0, end < 0 ? field.length : end).toString(encoding);
};

/** A tar number: NUL/space-terminated octal, or GNU base-256. */
export function tarNumber(field: Buffer): number {
  if (field[0] === 0o200 || field[0] === 0o377) {
    let value = 0n;
    for (const byte of field.subarray(1)) value = (value << 8n) | BigInt(byte);
    if (field[0] === 0o377) value -= 1n << BigInt(8 * (field.length - 1));
    return Number(value);
  }
  const digits = text(field).trim();
  if (!/^[0-7]*$/.test(digits)) throw new Error("Invalid tar header number");
  return digits === "" ? 0 : Number.parseInt(digits, 8);
}

function checkHeader(block: Buffer): void {
  const expected = tarNumber(block.subarray(148, 156));
  let unsigned = 0;
  let signed = 0;
  for (let index = 0; index < 512; index += 1) {
    const byte = index >= 148 && index < 156 ? 0x20 : block[index];
    unsigned += byte;
    signed += byte > 127 ? byte - 256 : byte;
  }
  if (expected !== unsigned && expected !== signed) throw new Error("Invalid tar header checksum");
}

/** The records of a pax extended header. */
function paxRecords(data: Buffer): Map<string, string> {
  const records = new Map<string, string>();
  let offset = 0;
  while (offset < data.length && data[offset] !== 0) {
    const space = data.indexOf(0x20, offset);
    const length = Number.parseInt(data.subarray(offset, space).toString("latin1"), 10);
    if (space < 0 || !Number.isInteger(length) || length <= space - offset || offset + length > data.length) {
      throw new Error("Invalid pax extended header");
    }
    const record = data.subarray(space + 1, offset + length - 1).toString("utf8");
    const equals = record.indexOf("=");
    if (equals < 0 || data[offset + length - 1] !== 0x0a) throw new Error("Invalid pax extended header");
    records.set(record.slice(0, equals), record.slice(equals + 1));
    offset += length;
  }
  return records;
}

const FILE_TYPES = new Set(["0", "\0", "7"]);
const GNU_TYPES = new Set(["L", "K", "S"]);
const padding = (size: number): number => (512 - (size % 512)) % 512;

/** Writes all of `chunk`, continuing after partial writes. */
async function writeAll(file: FileHandle, chunk: Buffer): Promise<void> {
  for (let offset = 0; offset < chunk.length; ) {
    const { bytesWritten } = await file.write(chunk, offset);
    if (bytesWritten === 0) throw new Error("Could not write an extracted file");
    offset += bytesWritten;
  }
}

/** Creates the new file `path`, fills it and sets its mode from the member's execute bits. */
async function writeMember(path: string, mode: number, fill: (file: FileHandle) => Promise<void>): Promise<void> {
  mkdirSync(dirname(path), { recursive: true });
  const file = await open(path, "wx");
  try {
    await fill(file);
  } finally {
    await file.close();
  }
  await chmod(path, mode & 0o111 ? 0o755 : 0o644);
}

async function unpackTar(artifact: string, destination: string, admission: Admission): Promise<void> {
  const source = createReadStream(artifact);
  const gunzip = createGunzip();
  source.on("error", (error) => gunzip.destroy(error));
  const reader = new ByteReader(source.pipe(gunzip));
  const globalRecords = new Map<string, string>();
  let localRecords = new Map<string, string>();
  let longName: string | null = null;
  let metadataBytes = 0;
  let first = true;
  try {
    for (;;) {
      const block = await reader.read(512);
      if (block === null || block.every((byte) => byte === 0)) {
        if (first) throw new Error("Empty tar archive");
        return;
      }
      first = false;
      checkHeader(block);
      const type = String.fromCharCode(block[156]);
      let size = tarNumber(block.subarray(124, 136));
      if (type === "x" || type === "g" || type === "L" || type === "K") {
        metadataBytes += size;
        if (size > MAX_METADATA_BYTES || metadataBytes > MAX_TOTAL_METADATA_BYTES) {
          throw new Error("Tar metadata headers exceed their limit");
        }
        const data = (await reader.read(size + padding(size)))?.subarray(0, size);
        if (data === undefined) throw new Error("Unexpected end of tar archive");
        if (type === "x") localRecords = paxRecords(data);
        else if (type === "g") {
          for (const [key, value] of paxRecords(data)) globalRecords.set(key, value);
        }
        else if (type === "L") longName = text(data);
        continue;
      }
      const paxSize = localRecords.get("size") ?? globalRecords.get("size");
      if (paxSize !== undefined) size = Number(paxSize);
      if (!Number.isSafeInteger(size) || size < 0) throw new Error("Invalid tar member size");
      let name = text(block.subarray(0, 100));
      const prefix = text(block.subarray(345, 500));
      const directory = type === "5" || (type === "\0" && name.endsWith("/"));
      if (prefix && !GNU_TYPES.has(type)) name = `${prefix}/${name}`;
      name = localRecords.get("path") ?? globalRecords.get("path") ?? longName ?? name;
      if (directory) name = name.replace(/\/+$/, "");
      localRecords.clear();
      longName = null;
      const path = join(destination, ...admission.admit(name, size));
      if (directory) {
        mkdirSync(path, { recursive: true });
        await reader.copy(size + padding(size), async () => {});
      } else if (FILE_TYPES.has(type)) {
        await writeMember(path, tarNumber(block.subarray(100, 108)), async (file) => {
          await reader.copy(size, (chunk) => writeAll(file, chunk));
        });
        await reader.copy(padding(size), async () => {});
      } else {
        throw new Error(`Unsupported tar member ${JSON.stringify(name)}`);
      }
    }
  } finally {
    await reader.close();
    source.destroy();
  }
}

interface ZipMember {
  name: string;
  mode: number;
  flags: number;
  method: number;
  crc: number;
  compressedSize: number;
  size: number;
  offset: number;
}

/** A NUL-terminated zip member name: UTF-8 when flag bit 11 is set, otherwise Latin-1. */
const zipName = (raw: Buffer, flags: number): string => text(raw, flags & 0x800 ? "utf8" : "latin1");

async function readAt(file: FileHandle, position: number, length: number): Promise<Buffer> {
  const buffer = Buffer.alloc(length);
  const { bytesRead } = await file.read(buffer, 0, length, position);
  if (bytesRead !== length) throw new Error("Truncated zip archive");
  return buffer;
}

/**
 * The central directory of a zip archive, including zip64 sizes and offsets.
 * The directory must lie within the file and declare no more than the entry limit.
 */
async function zipMembers(file: FileHandle, limits: Limits): Promise<ZipMember[]> {
  const { size } = await file.stat();
  const tailLength = Math.min(size, 22 + 0xffff);
  const tail = await readAt(file, size - tailLength, tailLength);
  const end = tail.lastIndexOf(Buffer.from([0x50, 0x4b, 0x05, 0x06]));
  if (end < 0 || end + 22 > tail.length) throw new Error("File is not a zip file");
  let count = tail.readUInt16LE(end + 10);
  let directorySize = tail.readUInt32LE(end + 12);
  let directoryOffset = tail.readUInt32LE(end + 16);
  if (count === 0xffff || directorySize === 0xffffffff || directoryOffset === 0xffffffff) {
    const locator = end - 20;
    if (locator < 0 || tail.readUInt32LE(locator) !== 0x07064b50) throw new Error("Invalid zip64 archive");
    const record = await readAt(file, Number(tail.readBigUInt64LE(locator + 8)), 56);
    if (record.readUInt32LE(0) !== 0x06064b50) throw new Error("Invalid zip64 archive");
    count = Number(record.readBigUInt64LE(32));
    directorySize = Number(record.readBigUInt64LE(40));
    directoryOffset = Number(record.readBigUInt64LE(48));
  }
  if (count > limits.entries) throw new Error(LIMIT_MESSAGE);
  if (!Number.isSafeInteger(directoryOffset + directorySize) || directoryOffset + directorySize > size) {
    throw new Error("Invalid zip central directory");
  }
  const directory = await readAt(file, directoryOffset, directorySize);
  const members: ZipMember[] = [];
  let offset = 0;
  for (let index = 0; index < count; index += 1) {
    if (offset + 46 > directory.length || directory.readUInt32LE(offset) !== 0x02014b50) {
      throw new Error("Invalid zip central directory");
    }
    const flags = directory.readUInt16LE(offset + 8);
    const nameLength = directory.readUInt16LE(offset + 28);
    const extraLength = directory.readUInt16LE(offset + 30);
    const commentLength = directory.readUInt16LE(offset + 32);
    const member: ZipMember = {
      name: zipName(directory.subarray(offset + 46, offset + 46 + nameLength), flags),
      mode: directory.readUInt32LE(offset + 38) >>> 16,
      flags,
      method: directory.readUInt16LE(offset + 10),
      crc: directory.readUInt32LE(offset + 16),
      compressedSize: directory.readUInt32LE(offset + 20),
      size: directory.readUInt32LE(offset + 24),
      offset: directory.readUInt32LE(offset + 42),
    };
    const extra = directory.subarray(offset + 46 + nameLength, offset + 46 + nameLength + extraLength);
    for (let field = 0; field + 4 <= extra.length; field += 4 + extra.readUInt16LE(field + 2)) {
      if (extra.readUInt16LE(field) !== 0x0001) continue;
      let position = field + 4;
      for (const key of ["size", "compressedSize", "offset"] as const) {
        if (member[key] === 0xffffffff) {
          member[key] = Number(extra.readBigUInt64LE(position));
          position += 8;
        }
      }
    }
    members.push(member);
    offset += 46 + nameLength + extraLength + commentLength;
  }
  return members;
}

const S_IFMT = 0o170000;
const S_IFDIR = 0o040000;
const S_IFREG = 0o100000;

async function unpackZip(artifact: string, destination: string, admission: Admission, limits: Limits): Promise<void> {
  const archive = await open(artifact, "r");
  try {
    for (const member of await zipMembers(archive, limits)) {
      const format = member.mode & S_IFMT;
      if (format !== 0 && format !== S_IFDIR && format !== S_IFREG) {
        throw new Error(`Unsupported zip member ${JSON.stringify(member.name)}`);
      }
      const path = join(destination, ...admission.admit(member.name, member.size));
      if (member.name.endsWith("/")) {
        mkdirSync(path, { recursive: true });
        continue;
      }
      if (member.flags & 0x1) throw new Error(`Encrypted zip member ${JSON.stringify(member.name)}`);
      if (member.method !== 0 && member.method !== 8) {
        throw new Error(`Unsupported compression in zip member ${JSON.stringify(member.name)}`);
      }
      const local = await readAt(archive, member.offset, 30);
      if (local.readUInt32LE(0) !== 0x04034b50) throw new Error("Bad zip local file header");
      const localNameLength = local.readUInt16LE(26);
      if (zipName(await readAt(archive, member.offset + 30, localNameLength), member.flags) !== member.name) {
        throw new Error(`File name in directory ${JSON.stringify(member.name)} and header differ`);
      }
      const start = member.offset + 30 + localNameLength + local.readUInt16LE(28);
      await writeMember(path, member.mode, async (file) => {
        const source =
          member.compressedSize === 0
            ? Readable.from([])
            : createReadStream(artifact, { start, end: start + member.compressedSize - 1 });
        const stages = member.method === 8 ? [createInflateRaw()] : [];
        let written = 0;
        let checksum = 0;
        await pipeline(source, ...stages, async (chunks: AsyncIterable<Buffer>) => {
          for await (const chunk of chunks) {
            written += chunk.length;
            if (written > member.size) throw new Error(`Zip member ${JSON.stringify(member.name)} exceeds its size`);
            checksum = crc32(chunk, checksum);
            await writeAll(file, chunk);
          }
        });
        if (written !== member.size || checksum !== member.crc) {
          throw new Error(`Bad CRC-32 for zip member ${JSON.stringify(member.name)}`);
        }
      });
    }
  } finally {
    await archive.close();
  }
}

/**
 * Extracts only regular files and directories of `artifact` into the new
 * folder `destination`, as executable (0755) or plain (0644) files.
 */
export async function unpack(
  artifact: string,
  destination: string,
  options: { zip?: boolean; limits?: Limits } = {},
): Promise<void> {
  mkdirSync(destination);
  const limits = options.limits ?? DEFAULT_LIMITS;
  const admission = new Admission(limits);
  if (options.zip) await unpackZip(artifact, destination, admission, limits);
  else await unpackTar(artifact, destination, admission);
}
