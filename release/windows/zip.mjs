// Reads release ZIPs, and writes them the way the native builders do: the
// files of one folder, deflated in sorted order.

import fs from 'node:fs';
import path from 'node:path';
import { crc32, deflateRawSync, inflateRawSync } from 'node:zlib';

const DOS_EPOCH = 0x00210000; // 1980-01-01 00:00, the earliest ZIP time.
const UTF8_NAMES = 0x800;
const MAX_SIZE = 0xffffffff;

/** Shield's portable ZIP and PowerShell installer put shield.exe at the archive root. */
export function windowsPackageRoot(product, version, target) {
  return product === 'shield' ? '' : `${product}-${version}-${target}`;
}

/** Every regular file below `root` as sorted `/` paths; links and devices are refused. */
export function filesBelow(root) {
  const files = [];
  for (const entry of fs.readdirSync(root, { recursive: true, withFileTypes: true })) {
    if (entry.isDirectory()) continue;
    const relative = path.relative(root, path.join(entry.parentPath, entry.name)).split(path.sep).join('/');
    if (!entry.isFile()) throw new Error(`Unsupported package entry ${relative}.`);
    files.push(relative);
  }
  return files.sort();
}

/** Writes the files of `folder` to the new archive `file`, under `root`/ unless it is empty. */
export function writeZip(folder, root, file) {
  const local = [];
  const central = [];
  let offset = 0;
  const names = filesBelow(folder);
  if (names.length >= 0xffff) throw new Error('The package has too many files for a ZIP archive.');
  for (const relative of names) {
    const content = fs.readFileSync(path.join(folder, relative));
    const packed = deflateRawSync(content);
    const name = Buffer.from(root ? `${root}/${relative}` : relative);
    // The fields the local and central headers share, from "version needed".
    const shared = Buffer.alloc(26);
    shared.writeUInt16LE(20, 0);
    shared.writeUInt16LE(UTF8_NAMES, 2);
    shared.writeUInt16LE(8, 4);
    shared.writeUInt32LE(DOS_EPOCH, 6);
    shared.writeUInt32LE(crc32(content), 10);
    shared.writeUInt32LE(packed.length, 14);
    shared.writeUInt32LE(content.length, 18);
    shared.writeUInt16LE(name.length, 22);
    local.push(Buffer.from('PK\x03\x04', 'latin1'), shared, name, packed);
    const tail = Buffer.alloc(14);
    tail.writeUInt32LE(offset, 10);
    central.push(Buffer.from('PK\x01\x02\x14\x00', 'latin1'), shared, tail, name);
    offset += 4 + shared.length + name.length + packed.length;
    if (offset > MAX_SIZE) throw new Error('The package is too large for a ZIP archive.');
  }
  const directory = Buffer.concat(central);
  const end = Buffer.alloc(22);
  end.write('PK\x05\x06', 'latin1');
  end.writeUInt16LE(names.length, 8);
  end.writeUInt16LE(names.length, 10);
  end.writeUInt32LE(directory.length, 12);
  end.writeUInt32LE(offset, 16);
  fs.writeFileSync(file, Buffer.concat([...local, directory, end]), { flag: 'wx' });
}

const LIMITS = { entries: 20_000, bytes: 512 * 1024 * 1024 };

function memberParts(name, seen) {
  const parts = name.replace(/\/$/, '').split('/');
  // Windows reads a colon as a drive or stream name.
  if (/[\\:\0]/.test(name) || parts.some(part => ['', '.', '..'].includes(part)) || seen.has(parts.join('/'))) {
    throw new Error(`Invalid or duplicate archive member ${JSON.stringify(name)}.`);
  }
  seen.add(parts.join('/'));
  return parts;
}

/** Extracts the regular files of the release ZIP `file` into the new folder `destination`. */
export function extractZip(file, destination, limits = LIMITS) {
  const bytes = fs.readFileSync(file);
  const end = bytes.lastIndexOf('PK\x05\x06', undefined, 'latin1');
  if (end < 0 || end + 22 > bytes.length) throw new Error(`${path.basename(file)} is not a ZIP archive.`);
  const count = bytes.readUInt16LE(end + 10);
  if (count > limits.entries) throw new Error('The archive exceeds its extraction limits.');
  fs.mkdirSync(destination);
  const seen = new Set();
  let at = bytes.readUInt32LE(end + 16);
  let total = 0;
  for (let index = 0; index < count; index++) {
    if (bytes.toString('latin1', at, at + 4) !== 'PK\x01\x02') throw new Error('The archive has an invalid directory.');
    const flags = bytes.readUInt16LE(at + 8);
    const method = bytes.readUInt16LE(at + 10);
    const packedSize = bytes.readUInt32LE(at + 20);
    const size = bytes.readUInt32LE(at + 24);
    const nameLength = bytes.readUInt16LE(at + 28);
    const type = (bytes.readUInt32LE(at + 38) >>> 16) & 0o170000;
    const local = bytes.readUInt32LE(at + 42);
    const name = bytes.toString('utf8', at + 46, at + 46 + nameLength);
    const target = path.join(destination, ...memberParts(name, seen));
    total += size;
    if (total > limits.bytes) throw new Error('The archive exceeds its extraction limits.');
    if (![0, 0o040000, 0o100000].includes(type) || (flags & 1) || ![0, 8].includes(method)) {
      throw new Error(`Unsupported archive member ${JSON.stringify(name)}.`);
    }
    if (name.endsWith('/')) {
      fs.mkdirSync(target, { recursive: true });
    } else {
      if (bytes.toString('latin1', local, local + 4) !== 'PK\x03\x04') throw new Error('The archive has an invalid member header.');
      const start = local + 30 + bytes.readUInt16LE(local + 26) + bytes.readUInt16LE(local + 28);
      const packed = bytes.subarray(start, start + packedSize);
      const content = method === 8 ? inflateRawSync(packed, { maxOutputLength: Math.max(size, 1) }) : packed;
      if (content.length !== size || crc32(content) !== bytes.readUInt32LE(at + 16)) {
        throw new Error(`The archive member ${JSON.stringify(name)} is damaged.`);
      }
      fs.mkdirSync(path.dirname(target), { recursive: true });
      fs.writeFileSync(target, content, { flag: 'wx', mode: name.endsWith('.exe') ? 0o755 : 0o644 });
    }
    at += 46 + nameLength + bytes.readUInt16LE(at + 30) + bytes.readUInt16LE(at + 32);
  }
}
