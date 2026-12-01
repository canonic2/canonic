// Inside the verifier image: unpack a Linux release archive, audit its ELF
// files against the glibc ceiling, run its startup checks and print the
// verification record as one JSON line.
//
//   node /opt/canonic/linux-release/verify.ts <product> <x64|arm64> <artifact> <builder image ID>
import { mkdtempSync, readFileSync, rmSync, statSync } from "node:fs";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { unpack } from "./archive.ts";
import { BASE_IMAGE, GLIBC_CEILING, TARGETS, auditTree, digest } from "./elf.ts";
import type { Architecture, ElfFile } from "./elf.ts";
import { PRODUCTS, run, smoke } from "./smoke.ts";
import type { Product } from "./smoke.ts";

export interface Verification {
  product: Product;
  architecture: Architecture;
  base_image: string;
  builder_image: string;
  glibc_ceiling: string;
  artifact_sha256: string;
  elf: Record<string, ElfFile>;
  startup_checks: string[];
}

const IMAGE_ID = /^sha256:[0-9a-f]{64}$/;
const USAGE = "Usage: verify.ts <hub|testrun|workbench|shield> <x64|arm64> <artifact> <builder image ID>";

/** An invalid command line; the verifier exits with status 2. */
export class UsageError extends Error {}

/** The command-line arguments, or a usage error. */
export function parseArguments(argv: string[]): [Product, Architecture, string, string] {
  const [product, architecture, artifact, builder] = argv;
  if (
    argv.length !== 4 ||
    !PRODUCTS.includes(product as Product) ||
    !Object.hasOwn(TARGETS, architecture) ||
    artifact === ""
  ) {
    throw new UsageError(USAGE);
  }
  if (!IMAGE_ID.test(builder)) throw new UsageError("Expected the builder's immutable Docker image ID");
  return [product as Product, architecture as Architecture, artifact, builder];
}

/** The verification record, in the field order release drivers compare. */
export function verification(
  product: Product,
  architecture: Architecture,
  builder: string,
  checksum: string,
  elf: Record<string, ElfFile>,
  checks: string[],
): Verification {
  return {
    product,
    architecture,
    base_image: BASE_IMAGE,
    builder_image: builder,
    glibc_ceiling: GLIBC_CEILING,
    artifact_sha256: checksum,
    elf,
    startup_checks: checks,
  };
}

/** Refuses to run outside the pinned image of the requested architecture. */
function requireEnvironment(target: Architecture): void {
  if (process.arch !== "x64" && process.arch !== "arm64") {
    throw new Error(`Unsupported release architecture ${process.arch}`);
  }
  if (process.arch !== target || run(["getconf", "GNU_LIBC_VERSION"], { capture: true }) !== `glibc ${GLIBC_CEILING}`) {
    throw new Error(`Packaged checks require the target architecture and glibc ${GLIBC_CEILING}`);
  }
  if (process.env.CANONIC_LINUX_BASE_IMAGE !== BASE_IMAGE) {
    throw new Error("The verifier image was not built from the pinned base image");
  }
}

/** Workbench's bundled Node archive must match its manifest; it is unpacked beside the extension. */
async function unpackWorkbenchNode(root: string, target: Architecture): Promise<void> {
  const bundle = join(root, "extension/server/node/runtime/runtime.tar.gz");
  const manifest: unknown = JSON.parse(readFileSync(join(root, "extension/server/node/runtime/runtime.json"), "utf8"));
  const fields = typeof manifest === "object" && manifest !== null ? (manifest as Record<string, unknown>) : {};
  if (
    fields.target !== `linux-${target}` ||
    fields.size !== statSync(bundle).size ||
    fields.sha256 !== (await digest(bundle))
  ) {
    throw new Error("Workbench's bundled Node does not match its manifest");
  }
  await unpack(bundle, join(root, "unpacked-node"));
}

export async function verify(
  product: Product,
  target: Architecture,
  artifact: string,
  builder: string,
): Promise<Verification> {
  requireEnvironment(target);
  const checksum = await digest(artifact);
  const work = mkdtempSync(join(tmpdir(), "canonic-package-"));
  let elf: Record<string, ElfFile>;
  let checks: string[];
  try {
    const root = join(work, "package");
    await unpack(artifact, root, { zip: product === "workbench" });
    if (product === "workbench") await unpackWorkbenchNode(root, target);
    const { interpreter } = TARGETS[target];
    elf = await auditTree(root, target, (path) =>
      run(["readelf", "--wide", "--program-headers", "--dynamic", "--version-info", path], { capture: true }),
    );
    for (const [name, record] of Object.entries(elf)) {
      if (record.needed.length > 0) run([interpreter, "--list", join(root, name)], { capture: true });
    }
    checks = await smoke(product, target, root);
  } finally {
    rmSync(work, { recursive: true, force: true });
  }
  if ((await digest(artifact)) !== checksum) throw new Error("Linux package changed during verification");
  return verification(product, target, builder, checksum, elf, checks);
}

if (import.meta.main) {
  try {
    const result = await verify(...parseArguments(process.argv.slice(2)));
    process.stdout.write(`${JSON.stringify(result)}\n`);
  } catch (error) {
    process.stderr.write(`${(error as Error).message}\n`);
    process.exitCode = error instanceof UsageError ? 2 : 1;
  }
}
