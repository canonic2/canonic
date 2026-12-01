import assert from "node:assert/strict";
import { spawnSync } from "node:child_process";
import { fileURLToPath } from "node:url";
import { describe, test } from "node:test";
import { BASE_IMAGE } from "../elf.ts";
import { INITIALIZE_REQUEST, initialized } from "../smoke.ts";
import { parseArguments, verification } from "../verify.ts";

const BUILDER = `sha256:${"a".repeat(64)}`;

describe("arguments", () => {
  test("accept each product and architecture", () => {
    for (const product of ["hub", "testrun", "workbench", "shield"]) {
      for (const architecture of ["x64", "arm64"]) {
        assert.deepEqual(parseArguments([product, architecture, "/artifact", BUILDER]), [product, architecture, "/artifact", BUILDER]);
      }
    }
  });

  test("refuse unknown products, architectures and missing arguments", () => {
    for (const argv of [
      ["acme", "x64", "/artifact", BUILDER],
      ["hub", "amd64", "/artifact", BUILDER],
      ["hub", "toString", "/artifact", BUILDER],
      ["hub", "x64", "/artifact"],
      ["hub", "x64", "/artifact", BUILDER, "extra"],
    ]) {
      assert.throws(() => parseArguments(argv), /^Error: Usage: verify\.ts/, argv.join(" "));
    }
  });

  test("refuse a builder that is not an immutable image ID", () => {
    assert.throws(() => parseArguments(["hub", "x64", "/artifact", "acme-builder:latest"]), /immutable Docker image ID/);
  });

  test("exit with status 2 on invalid arguments", () => {
    const script = fileURLToPath(new URL("../verify.ts", import.meta.url));
    const usage = spawnSync(process.execPath, [script, "acme"], { encoding: "utf8" });
    assert.equal(usage.status, 2);
    assert.equal(usage.stdout, "");
    assert.match(usage.stderr, /^Usage: verify\.ts/);
    const builder = spawnSync(process.execPath, [script, "hub", "x64", "/artifact", "acme-builder:latest"], { encoding: "utf8" });
    assert.equal(builder.status, 2);
    assert.match(builder.stderr, /immutable Docker image ID/);
  });
});

test("the verification record keeps the release drivers' fields in order", () => {
  const elf = {
    "acme-1.0.0/acme": {
      interpreter: "/lib/ld-linux-aarch64.so.1",
      needed: ["libc.so.6"],
      symbol_versions: ["GLIBC_2.17"],
      weak_symbol_versions: [],
      soname: null,
      sha256: "b".repeat(64),
    },
  };
  const record = verification("shield", "arm64", BUILDER, "c".repeat(64), elf, ["shield --version", "shield skills-only MCP initialize"]);
  assert.deepEqual(Object.keys(record), [
    "product", "architecture", "base_image", "builder_image", "glibc_ceiling", "artifact_sha256", "elf", "startup_checks",
  ]);
  assert.deepEqual(Object.keys(record.elf["acme-1.0.0/acme"]), [
    "interpreter", "needed", "symbol_versions", "weak_symbol_versions", "soname", "sha256",
  ]);
  assert.equal(record.base_image, BASE_IMAGE);
  assert.equal(record.glibc_ceiling, "2.35");
  assert.equal(record.builder_image, BUILDER);
});

describe("MCP startup", () => {
  test("sends the release smoke client's initialize request", () => {
    assert.deepEqual(INITIALIZE_REQUEST, {
      jsonrpc: "2.0",
      id: 1,
      method: "initialize",
      params: { protocolVersion: "2025-06-18", capabilities: {}, clientInfo: { name: "release-smoke", version: "1" } },
    });
  });

  test("requires a named server in the reply to request 1", () => {
    assert.equal(initialized({ id: 1, result: { serverInfo: { name: "acme" } } }), true);
    assert.equal(initialized({ id: 1, result: { serverInfo: { name: "" } } }), false);
    assert.equal(initialized({ id: 1, error: { code: -32600 } }), false);
    assert.equal(initialized({ id: 2, result: { serverInfo: { name: "acme" } } }), false);
  });
});
