# Security policy

Canonic's tools run on developers' machines with access to their code, agents
and credentials. Shield enforces agent permissions, and Hub, Shield and Testrun
serve MCP tools to coding agents. We treat security reports as our highest
priority.

## Report a vulnerability

Report privately. Don't open a public issue, discussion or pull request.

- **Preferred:** [Report a vulnerability](https://github.com/canonic2/canonic/security/advisories/new)
  through GitHub's private vulnerability reporting.
- **Or email:** [security@canonic.sh](mailto:security@canonic.sh).

Include the product and version (`<tool> --version`), your OS and
architecture, how to reproduce the issue, and what an attacker gains. A proof
of concept helps; leave out real credentials and personal data.

We acknowledge reports within three business days and keep you updated until
the issue is resolved. We credit reporters in the advisory unless you ask us
not to.

## Supported versions

We fix security issues in the latest release of each product.

| Product | Supported |
| --- | --- |
| Shield | Latest release |
| Hub | Latest release |
| Testrun | Latest release |
| Workbench | Latest release of the VS Code extension |
| Libraries (Agent, MCP, Registry, Supervisor and TUI Kits, Lattice) | Latest commit on `main` |

## Scope

In scope: the products and libraries in this repository, their release
artifacts, and the [Shield permission packs](https://github.com/canonic2/shield-registry).

Examples of what we want to hear about:

- an agent getting past a Shield Deny or Ask, or approving its own request;
- a policy, approval form or confirmation that shows less than it grants;
- an MCP tool reading or writing outside the folders it was given;
- credential exposure, command injection or path traversal in any tool;
- tampered or unverifiable release artifacts.

Out of scope: issues that need an already compromised machine or account, and
reports from automated scanners without a demonstrated impact.
