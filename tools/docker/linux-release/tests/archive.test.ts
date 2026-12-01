import assert from "node:assert/strict";
import { mkdtempSync, readFileSync, rmSync, statSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { after, describe, test } from "node:test";
import { gzipSync as gzip } from "node:zlib";
import { Admission, tarNumber, unpack } from "../archive.ts";
import { paxRecord, tarGz, zip } from "./fixtures.ts";

const work = mkdtempSync(join(tmpdir(), "acme-archive-"));
after(() => rmSync(work, { recursive: true, force: true }));
let counter = 0;

/** Writes `bytes` as a new artifact and unpacks it into a new folder, returning that folder. */
async function extract(bytes: Buffer, options: Parameters<typeof unpack>[2] = {}): Promise<string> {
  counter += 1;
  const artifact = join(work, `artifact-${counter}`);
  writeFileSync(artifact, bytes);
  const destination = join(work, `package-${counter}`);
  await unpack(artifact, destination, options);
  return destination;
}

const mode = (path: string): number => statSync(path).mode & 0o777;

describe("member admission", () => {
  test("normalizes names and returns their components", () => {
    const admission = new Admission();
    assert.deepEqual(admission.admit("acme/./bin//acme", 10), ["acme", "bin", "acme"]);
    assert.deepEqual(admission.admit("acme/bin/", 0), ["acme", "bin"]);
  });

  test("refuses absolute, parent, backslash, empty and repeated names", () => {
    const admission = new Admission();
    admission.admit("acme/README.md", 1);
    for (const name of ["/etc/passwd", "acme/../../escape", "acme\\bin", "", ".", "./", "acme/./README.md"]) {
      assert.throws(() => admission.admit(name, 0), /Invalid or duplicate archive member/, name);
    }
  });

  test("refuses archives past the entry or expanded size limit", () => {
    const entries = new Admission({ entries: 2, bytes: 100 });
    entries.admit("a", 1);
    entries.admit("b", 1);
    assert.throws(() => entries.admit("c", 1), /exceeds extraction limits/);
    const bytes = new Admission({ entries: 10, bytes: 100 });
    bytes.admit("a", 60);
    assert.throws(() => bytes.admit("b", 41), /exceeds extraction limits/);
  });
});

test("tar numbers read octal and GNU base-256 fields", () => {
  assert.equal(tarNumber(Buffer.from("00000000144\0", "latin1")), 100);
  assert.equal(tarNumber(Buffer.from("     144 \0", "latin1")), 100);
  assert.equal(tarNumber(Buffer.from([0x80, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0x01, 0x00])), 256);
  assert.throws(() => tarNumber(Buffer.from("12x\0", "latin1")), /Invalid tar header number/);
});

describe("tar archives", () => {
  test("extract files and folders with normalized modes", async () => {
    const root = await extract(
      tarGz([
        { name: "acme/", type: "5", mode: 0o700 },
        { name: "acme/bin/acme", data: "#!/bin/sh\n", mode: 0o750 },
        { name: "acme/README.md", data: "Acme\n", mode: 0o600 },
      ]),
    );
    assert.equal(readFileSync(join(root, "acme/README.md"), "utf8"), "Acme\n");
    assert.equal(mode(join(root, "acme/bin/acme")), 0o755);
    assert.equal(mode(join(root, "acme/README.md")), 0o644);
  });

  test("use pax paths, GNU long names and ustar prefixes", async () => {
    const long = `acme/${"nested/".repeat(20)}acme.txt`;
    const root = await extract(
      tarGz([
        { name: "PaxHeader", type: "x", data: paxRecord("path", long) },
        { name: "ignored", data: "pax\n" },
        { name: "././@LongLink", type: "L", data: "acme/gnu-long-name.txt\0" },
        { name: "truncated", data: "gnu\n" },
        { name: "acme.txt", prefix: "acme/prefixed", data: "prefix\n" },
      ]),
    );
    assert.equal(readFileSync(join(root, long), "utf8"), "pax\n");
    assert.equal(readFileSync(join(root, "acme/gnu-long-name.txt"), "utf8"), "gnu\n");
    assert.equal(readFileSync(join(root, "acme/prefixed/acme.txt"), "utf8"), "prefix\n");
  });

  test("apply local pax overrides for one member while retaining global records", async () => {
    const root = await extract(
      tarGz([
        { name: "GlobalPaxHeader", type: "g", data: paxRecord("path", "acme/global.txt") },
        { name: "GlobalPaxHeader", type: "g", data: paxRecord("comment", "Acme") },
        { name: "PaxHeader", type: "x", data: paxRecord("path", "acme/local.txt") + paxRecord("size", "1") },
        { name: "ignored-local", data: "local" },
        { name: "ignored-global", data: "global" },
      ]),
    );
    assert.equal(readFileSync(join(root, "acme/local.txt"), "utf8"), "l");
    assert.equal(readFileSync(join(root, "acme/global.txt"), "utf8"), "global");
  });

  test("read each metadata header by its own length", async () => {
    const root = await extract(
      tarGz([
        { name: "GlobalPaxHeader", type: "g", data: paxRecord("size", "3") },
        { name: "PaxHeader", type: "x", data: paxRecord("path", "acme/sized.txt") },
        { name: "ignored", data: "abc" },
      ]),
    );
    assert.equal(readFileSync(join(root, "acme/sized.txt"), "utf8"), "abc");
  });

  test("bound the metadata headers of one archive", async () => {
    const header = { name: "PaxHeader", type: "x", data: paxRecord("comment", "x".repeat(1000 * 1000)) };
    await assert.rejects(extract(tarGz(Array.from({ length: 17 }, () => header))), /Tar metadata headers exceed their limit/);
    const large = { name: "PaxHeader", type: "x", data: paxRecord("comment", "x".repeat(1024 * 1024)) };
    await assert.rejects(extract(tarGz([large])), /Tar metadata headers exceed their limit/);
  });

  test("refuse links, escapes and duplicates", async () => {
    await assert.rejects(extract(tarGz([{ name: "acme/link", type: "2" }])), /Unsupported tar member "acme\/link"/);
    await assert.rejects(extract(tarGz([{ name: "acme/hard", type: "1" }])), /Unsupported tar member/);
    await assert.rejects(extract(tarGz([{ name: "../escape", data: "x" }])), /Invalid or duplicate archive member/);
    await assert.rejects(
      extract(tarGz([{ name: "acme/a", data: "1" }, { name: "./acme/a", data: "2" }])),
      /Invalid or duplicate archive member "\.\/acme\/a"/,
    );
  });

  test("apply the size limit to member data", async () => {
    const archive = tarGz([{ name: "acme/big", data: Buffer.alloc(2048) }]);
    await assert.rejects(extract(archive, { limits: { entries: 10, bytes: 1024 } }), /exceeds extraction limits/);
  });

  test("refuse corrupt headers and truncated data", async () => {
    const plain = Buffer.alloc(1536);
    plain.write("acme", 0);
    await assert.rejects(extract(gzip(plain)), /Invalid tar header checksum/);
    await assert.rejects(extract(Buffer.from("not gzip")), /incorrect header check/);
  });

  test("refuse an existing destination", async () => {
    const artifact = join(work, "existing.tar.gz");
    writeFileSync(artifact, tarGz([{ name: "acme", data: "x" }]));
    await assert.rejects(unpack(artifact, work), /EEXIST/);
  });
});

describe("zip archives", () => {
  test("extract stored and deflated files and folders", async () => {
    const root = await extract(
      zip([
        { name: "extension/", mode: 0o040755 },
        { name: "extension/server/bin/workbench", data: "acme".repeat(100), mode: 0o100755, deflate: true },
        { name: "extension/package.json", data: "{}\n", mode: 0 },
      ]),
      { zip: true },
    );
    assert.equal(readFileSync(join(root, "extension/server/bin/workbench"), "utf8"), "acme".repeat(100));
    assert.equal(mode(join(root, "extension/server/bin/workbench")), 0o755);
    assert.equal(mode(join(root, "extension/package.json")), 0o644);
  });

  test("refuse symbolic links, escapes and corrupt data", async () => {
    await assert.rejects(extract(zip([{ name: "acme/link", data: "/etc", mode: 0o120777 }]), { zip: true }), /Unsupported zip member "acme\/link"/);
    await assert.rejects(extract(zip([{ name: "../escape", data: "x" }]), { zip: true }), /Invalid or duplicate archive member/);
    await assert.rejects(extract(zip([{ name: "acme/a", data: "acme", crc: 1 }]), { zip: true }), /Bad CRC-32/);
    await assert.rejects(extract(Buffer.from("not a zip"), { zip: true }), /File is not a zip file/);
  });

  test("refuse a central directory outside the file or over the entry limit before reading it", async () => {
    const archive = zip([{ name: "acme/a", data: "acme" }, { name: "acme/b", data: "acme" }]);
    const oversized = Buffer.from(archive);
    oversized.writeUInt32LE(0xfffffff0, oversized.length - 22 + 12);
    await assert.rejects(extract(oversized, { zip: true }), /Invalid zip central directory/);
    await assert.rejects(extract(archive, { zip: true, limits: { entries: 1, bytes: 1024 } }), /exceeds extraction limits/);
  });
});
