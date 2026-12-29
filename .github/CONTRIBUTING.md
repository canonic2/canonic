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

Rust pull requests run CI on Linux and Windows. For macOS coverage before
merge, maintainers can run the affected product's CI workflow on the branch
from GitHub Actions. Release checks on `main` require macOS tests to pass.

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

## Feedback

By submitting an issue, comment, idea or other feedback, you agree that
Canonic may use it without obligation or compensation to you.

## Conduct

Everyone taking part in this repository's issues and discussions follows the
[code of conduct](CODE_OF_CONDUCT.md).
