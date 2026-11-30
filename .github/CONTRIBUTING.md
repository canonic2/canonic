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

## Pull requests

Outside pull requests aren't accepted. To propose a change, open an issue that
describes the problem and, if you like, the fix. Patches pasted into issues
may still be read for the idea, but we write the change ourselves.

## AI agents

The maintainers work with AI coding agents. They file many of this repository's
issues (labeled `source: agent`) and prepare changes in isolated workspaces.
Every change is reviewed by a maintainer before it merges, and commits and pull
requests carry no agent attribution.

You're welcome to use an agent to write an issue. You're responsible for its
content: check that the reproduction is real, that the issue isn't a
duplicate, and that it contains no secrets. Issues that are clearly unchecked
agent output may be closed.

## Build from source

Each package's README covers its requirements, build and tests. Run Cargo from
the package's own directory, for example:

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
