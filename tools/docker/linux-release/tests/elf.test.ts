import assert from "node:assert/strict";
import { mkdirSync, mkdtempSync, rmSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { after, describe, test } from "node:test";
import { auditTree, checkLibraryClosure, elfKind, elfRequirements, requireGlibc } from "../elf.ts";
import type { ElfRecord } from "../elf.ts";
import { ACME_REPORT, elfHeader } from "./fixtures.ts";

const ARM64_LOADER = "/lib/ld-linux-aarch64.so.1";

describe("readelf reports", () => {
  test("record the loader, libraries, symbol versions and soname", () => {
    assert.deepEqual(elfRequirements(ACME_REPORT, ARM64_LOADER), {
      interpreter: ARM64_LOADER,
      needed: ["libacme.so.1", "libc.so.6", "libgcc_s.so.1"],
      symbol_versions: ["GCC_3.0", "GLIBC_2.17", "GLIBC_2.34", "GLIBC_2.35"],
      weak_symbol_versions: ["GLIBC_2.35"],
      soname: null,
    });
  });

  test("record a shared library's soname without a loader", () => {
    const report = " 0x000000000000000e (SONAME)             Library soname: [libacme.so.1]\n";
    assert.deepEqual(elfRequirements(report, ARM64_LOADER), {
      interpreter: null,
      needed: [],
      symbol_versions: [],
      weak_symbol_versions: [],
      soname: "libacme.so.1",
    });
  });

  test("refuse another architecture's loader", () => {
    assert.throws(() => elfRequirements(ACME_REPORT, "/lib64/ld-linux-x86-64.so.2"), /Unexpected ELF interpreter \/lib\/ld-linux-aarch64\.so\.1/);
  });

  test("refuse library search paths outside the package", () => {
    for (const path of ["/usr/lib", "", "$ORIGIN/../lib:/opt/acme", "$ORIGINAL", "lib"]) {
      const report = ` 0x000000000000000f (RPATH)              Library rpath: [${path}]\n`;
      assert.throws(() => elfRequirements(report, ARM64_LOADER), /Unsupported library search path/, path);
    }
  });

  test("refuse glibc versions above the ceiling, including weak ones", () => {
    const above = ACME_REPORT.replace("GLIBC_2.35  Flags: WEAK", "GLIBC_2.36  Flags: WEAK");
    assert.throws(() => elfRequirements(above, ARM64_LOADER), /glibc 2\.36 exceeds the release ceiling 2\.35/);
    const unknown = ACME_REPORT.replace("GLIBC_2.17", "GLIBC_PRIVATE");
    assert.throws(() => elfRequirements(unknown, ARM64_LOADER), /Unsupported glibc ABI requirement GLIBC_PRIVATE/);
  });
});

test("the glibc ceiling compares versions numerically", () => {
  for (const version of ["2.35", "2.34.9", "2.4", "1.99", "2"]) requireGlibc(version);
  for (const version of ["2.36", "2.35.1", "3.0", "2.100"]) {
    assert.throws(() => requireGlibc(version), /exceeds the release ceiling/, version);
  }
});

describe("ELF headers", () => {
  test("ignore files that are not ELF", () => {
    assert.equal(elfKind(Buffer.from("#!/bin/sh\n"), "acme.sh", 183), null);
  });

  test("accept executables and shared libraries of the target", () => {
    assert.equal(elfKind(elfHeader(183, 2), "acme", 183), 2);
    assert.equal(elfKind(elfHeader(183, 3), "libacme.so.1", 183), 3);
  });

  test("refuse another architecture, a short header or another ELF type", () => {
    assert.throws(() => elfKind(elfHeader(62), "acme", 183), /acme: wrong ELF architecture or header/);
    assert.throws(() => elfKind(elfHeader(183).subarray(0, 20), "acme", 183), /wrong ELF architecture/);
    assert.throws(() => elfKind(elfHeader(183, 1), "acme.o", 183), /acme\.o: expected an ELF executable or shared library/);
  });
});

describe("library closure", () => {
  const record = (needed: string[], soname: string | null = null): ElfRecord => ({
    interpreter: null,
    needed,
    symbol_versions: [],
    weak_symbol_versions: [],
    soname,
  });

  test("accepts libraries from the system or the package", () => {
    checkLibraryClosure(
      {
        "acme/bin/acme": record(["libc.so.6", "libacme.so.1", "libhelper.so", "ld-linux-aarch64.so.1"]),
        "acme/lib/libacme.so.1.2": record([], "libacme.so.1"),
        "acme/lib/libhelper.so": record([]),
      },
      ARM64_LOADER,
    );
  });

  test("refuses libraries nobody provides", () => {
    assert.throws(
      () => checkLibraryClosure({ "acme/bin/acme": record(["libc.so.6", "libssl.so.3", "libacme.so.1"]) }, ARM64_LOADER),
      /acme\/bin\/acme: undeclared runtime libraries libssl\.so\.3, libacme\.so\.1/,
    );
  });
});

describe("package audit", () => {
  const root = mkdtempSync(join(tmpdir(), "acme-audit-"));
  after(() => rmSync(root, { recursive: true, force: true }));

  test("records every ELF file in path order with its digest", async () => {
    const tree = join(root, "ok");
    mkdirSync(join(tree, "acme/bin"), { recursive: true });
    mkdirSync(join(tree, "acme-tools"), { recursive: true });
    writeFileSync(join(tree, "acme/bin/acme"), elfHeader(183));
    writeFileSync(join(tree, "acme-tools/helper"), elfHeader(183));
    writeFileSync(join(tree, "acme/README.md"), "Acme\n");
    const reports: string[] = [];
    const files = await auditTree(tree, "arm64", (path) => {
      reports.push(path);
      return ACME_REPORT.replace("libacme.so.1", "libc.so.6");
    });
    assert.deepEqual(Object.keys(files), ["acme/bin/acme", "acme-tools/helper"]);
    assert.equal(reports.length, 2);
    assert.match(files["acme/bin/acme"].sha256, /^[0-9a-f]{64}$/);
    assert.deepEqual(files["acme/bin/acme"].needed, ["libc.so.6", "libgcc_s.so.1"]);
  });

  test("checks the libraries of an ELF file named __proto__", async () => {
    const tree = join(root, "proto");
    mkdirSync(join(tree, "acme"), { recursive: true });
    writeFileSync(join(tree, "__proto__"), elfHeader(183));
    writeFileSync(join(tree, "acme/acme"), elfHeader(183));
    const report = (path: string): string =>
      ACME_REPORT.replace("libacme.so.1", path.endsWith("__proto__") ? "libssl.so.3" : "libc.so.6");
    await assert.rejects(auditTree(tree, "arm64", report), /__proto__: undeclared runtime libraries libssl\.so\.3/);
  });

  test("records an ELF file named __proto__", async () => {
    const tree = join(root, "proto-ok");
    mkdirSync(join(tree, "acme"), { recursive: true });
    writeFileSync(join(tree, "__proto__"), elfHeader(183));
    writeFileSync(join(tree, "acme/acme"), elfHeader(183));
    const files = await auditTree(tree, "arm64", () => ACME_REPORT.replace("libacme.so.1", "libc.so.6"));
    assert.deepEqual(Object.keys(JSON.parse(JSON.stringify(files))), ["__proto__", "acme/acme"]);
  });

  test("names the file whose report is refused", async () => {
    const tree = join(root, "refused");
    mkdirSync(join(tree, "acme"), { recursive: true });
    writeFileSync(join(tree, "acme/acme"), elfHeader(183));
    await assert.rejects(
      auditTree(tree, "arm64", () => ACME_REPORT.replace("GLIBC_2.34", "GLIBC_2.38")),
      /^Error: acme\/acme: glibc 2\.38 exceeds the release ceiling 2\.35$/,
    );
  });

  test("refuses a package without ELF files or with another architecture", async () => {
    const empty = join(root, "empty");
    mkdirSync(empty);
    writeFileSync(join(empty, "README.md"), "Acme\n");
    await assert.rejects(auditTree(empty, "arm64", () => ""), /Package contains no Linux ELF executable/);
    writeFileSync(join(empty, "acme"), elfHeader(62));
    await assert.rejects(auditTree(empty, "arm64", () => ""), /acme: wrong ELF architecture/);
  });
});
