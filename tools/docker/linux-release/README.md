# Linux release container

A pinned GNU/Linux environment for building and checking Canonic's portable
Linux release archives. Packages build their archives in the `builder` image
and check them in the `verifier` image, so every product is held to the same
base system, glibc ceiling and checks.

Both stages start from Ubuntu 22.04 at a fixed digest, which sets the glibc
2.35 baseline. A verified archive needs nothing newer than glibc 2.35 and
links only to the archive's own libraries and a short list of system
libraries (`libc`, `libm`, `libdl`, `libpthread`, `librt`, `libresolv`,
`libutil`, `libgcc_s`, `libstdc++` and `libatomic`). A target system still
needs the archive's architecture and those libraries.

## Stages

| Stage | Contents | Used for |
| --- | --- | --- |
| `verifier` | Ubuntu 22.04, `binutils` (`readelf`), `libstdc++6`, `libatomic1`, Node 24.23.0 and the verifier in `/opt/canonic/linux-release/` | Checking a finished archive, read-only and without network |
| `builder` | Everything in `verifier`, plus `build-essential`, x64 and arm64 GNU cross compilers, `pkg-config`, GStreamer core and base development headers, `perl`, OpenJDK 17 and `rustup-init` 1.28.2 | Compiling a package with `cargo xtask`, with Cargo and rustup state in a mounted `/cache` |

Node is downloaded from nodejs.org and checked against the SHA-256 published
for each architecture; `rustup-init` is checked against its published
`.sha256`. The builder sets `CARGO_HOME=/cache/cargo`,
`RUSTUP_HOME=/cache/rustup` and `CARGO_TARGET_DIR=/cache/target`, so a build
installs its toolchain from the package's `rust-toolchain.toml` into the cache
on first use (`rustup-init -y --profile minimal --default-toolchain none`).

## Build the images

From the repository root, build with this folder as the context. Pass the
pinned base image and the Docker architecture (`amd64` or `arm64`):

```sh
docker build --platform linux/arm64 --target verifier \
  --build-arg BASE_IMAGE=docker.io/library/ubuntu@sha256:b000e69a50ff940390233025e7a337fb8469b509e2334fa4d018ac30f3e18cdb \
  --build-arg TARGETARCH=arm64 \
  --tag canonic-linux-verifier:arm64-<key> \
  tools/docker/linux-release
```

Use `--target builder` for the builder. The verifier refuses to run in an image
built from any other base image.

Tag images with a key derived from the base image and the contents of this
folder (the `Dockerfile` and the verifier sources copied into the image), so a
change to either builds a new image. Release records name images by their
immutable ID, from `docker image inspect --format '{{.Id}}' <tag>`.

## Verify an archive

Run the verifier image for the archive's architecture with the archive mounted
at `/artifact`, read-only, without network and as the host user:

```sh
docker run --rm --platform linux/arm64 --network none --read-only \
  --tmpfs /tmp:exec --user "$(id -u):$(id -g)" \
  --mount type=bind,src=/path/to/acme-1.0.0-aarch64-unknown-linux-gnu.tar.gz,dst=/artifact,readonly \
  <verifier image ID> \
  node /opt/canonic/linux-release/verify.ts <product> arm64 /artifact <builder image ID>
```

`<product>` is `hub`, `testrun`, `shield` (gzip tar archives) or `workbench`
(a VSIX). The builder image ID is the `sha256:` ID of the image that built the
archive; it is recorded, not inspected.

The verifier:

1. checks that it runs on the requested architecture with glibc 2.35;
2. extracts the archive into `/tmp`, admitting only regular files and folders,
   at most 20,000 members and 2 GiB, with no absolute, `..`, backslash or
   repeated names; for Workbench it also checks and extracts the bundled Node
   runtime against `runtime.json`;
3. reads every ELF file with `readelf`, refusing another architecture, another
   program loader, library search paths outside `$ORIGIN`, glibc symbol
   versions above 2.35 and libraries neither the system nor the package
   provides, then resolves each one's libraries with the loader's `--list`;
4. runs the product's startup checks: `--version`, then its MCP or HTTP
   server in an empty project folder;
5. checks that the archive did not change during verification.

It exits with status 0 and prints one JSON line on success, status 1 and a
message on standard error when a check fails, and status 2 for invalid
arguments, including a builder ID that is not a `sha256:` image ID.

## Output

The JSON record is a stable contract that release drivers compare and publish
beside the archive as `<archive>.linux.json`:

| Field | Value |
| --- | --- |
| `product` | The product argument |
| `architecture` | `x64` or `arm64` |
| `base_image` | The pinned Ubuntu image reference |
| `builder_image` | The builder image ID argument |
| `glibc_ceiling` | `"2.35"` |
| `artifact_sha256` | The archive's SHA-256 |
| `elf` | Each ELF file's path in the archive, mapped to `interpreter`, `needed`, `symbol_versions`, `weak_symbol_versions`, `soname` and `sha256` |
| `startup_checks` | The names of the checks that passed |

The startup checks for each product are:

| Product | `startup_checks` |
| --- | --- |
| `hub` | `hub --version`, `hub MCP catalog` |
| `testrun` | `testrun --version`, `testrun MCP initialize` |
| `shield` | `shield --version`, `shield skills-only MCP initialize` |
| `workbench` | `workbench --version`, `node --version`, `workbench serve and HTTP` |

Drivers that publish the record add their own fields, such as
`verifier_image`, after reading it.

## Development

The verifier is TypeScript run directly by Node 24, with no build step and no
dependencies. Run its tests from this folder:

```sh
node --test
```

Tests cover readelf report parsing, the glibc ceiling, library search paths,
archive member admission and limits, server startup and shutdown with small
Node fixtures, and the record's shape. Checking a real archive needs the
verifier image.
