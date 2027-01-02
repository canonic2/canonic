# Contributing

Canonic's source is public, but it isn't open to outside contributions. The
code is licensed under the [Canonic Proprietary License](../LICENSE), and only
the maintainers can open pull requests. Your issues, ideas and questions are
welcome, and they shape what we build.

## Report a bug or request a feature

Open an issue with the [bug report](https://github.com/canonic2/canonic/issues/new?template=bug.yml)
or [feature request](https://github.com/canonic2/canonic/issues/new?template=feature.yml)
form. Start the title with the product, such as `[Shield]` or `[Hub]`.

- Search open and closed issues first. If one already covers it, add a comment
  with anything new, such as another reproduction or version.
- Include the version (`<tool> --version`), your OS and architecture, the exact
  command or MCP tool call, what you expected and what happened.
- Leave out tokens, credentials and personal data.
- Report security problems privately, as [SECURITY.md](SECURITY.md) describes.

For questions and open-ended ideas, use
[Discussions](https://github.com/canonic2/canonic/discussions).

## How issues are triaged

New issues get `needs-triage` and a product label automatically. A maintainer
then:

- sets a priority: `P0` (critical), `P1` (high), `P2` (planned) or `P3` (low);
- or asks for more with `needs-info`, or marks `needs-decision` or `blocked`;
- or closes it as a duplicate or not planned.

Issues waiting on `needs-info` get a reminder after 14 days and close 7 days
later if nothing changes. Reply or reopen with the details at any time.

`in progress` means a maintainer has picked up the issue. Follow the linked
pull request for its review status.

## Pull requests

Outside pull requests aren't accepted. To propose a change, open an issue that
describes the problem and, if you like, the fix. Patches pasted into issues
may still be read for the idea, but we write the change ourselves.

Pull requests start as drafts. Once ready, they move through `in review` and
either `changes requested` or `review passed`. `fixes verified` means the fixes
are ready for an independent review of the updated commit.

CI uses the changed paths on each pull request, including requests that
target another branch in a stack. Rust checks run on Linux and Windows x64.
For macOS and Windows ARM64 coverage before merge, maintainers can dispatch
the affected product's CI workflow on the branch. Releases require a
successful run on the release commit on `main`.

## AI tools

You're welcome to use an AI tool to help write an issue or comment. You're
responsible for what it says: check that the reproduction is real, that the
issue isn't a duplicate, and that it contains no secrets. Issues that are
clearly unchecked AI output may be closed.

## Build from source

Each package's `DEVELOPMENT.md` covers its requirements, build and tests. Run
Cargo from the package's own directory, for example:

```sh
cd packages/agent-kit
cargo nextest run --locked --all-features
```

## Rust kit checks

Run Cargo in the kit directory so rustup uses its pinned nightly, rustfmt,
Clippy and LLVM tools. Install the additional tools you need there.

```sh
cargo install --locked cargo-nextest@0.9.146 cargo-deny@0.20.2 cargo-llvm-cov@0.9.1
cargo install --locked cargo-sweep
```

Choose checks individually from the kit's `DEVELOPMENT.md`. Linux CI checks
formatting, Clippy, tests, documentation examples and archive contents.
Windows runs Clippy and native tests. Nextest continues after failures and
stops slow tests after four 30-second intervals. See [Driver Kit](../packages/driver-kit/DEVELOPMENT.md#build-and-verify)
for its native prerequisites, lint groups and Windows test selection.
Use cargo-deny for dependency policy, cargo-llvm-cov for local coverage and
cargo-sweep only when the build directory is idle.

When adding a kit, include its CI and release workflows, Cargo Dependabot
entry, scheduled advisory checks and publication list. Add a CI path for
each local kit in a consumer's `Cargo.lock`, including transitive dependencies.
Run the parity check from the repository root with Python 3.11 or later.

```sh
python3 -B -m unittest discover -s .github/scripts -p test_kit_parity.py
```

## Feedback

By submitting an issue, comment, idea or other feedback, you agree that
Canonic may use it without obligation or compensation to you.

## Conduct

Everyone taking part in this repository's issues and discussions follows the
[code of conduct](CODE_OF_CONDUCT.md).
