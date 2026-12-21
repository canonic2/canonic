<img src="docs/assets/product-icon.png" width="56" height="56" alt="">

# Canonic Workbench

Review a project's pages side by side at device widths on a VS Code canvas.
Compare HTML pages, component previews, Storybook stories, and running apps.
Annotate a page and share the result with a coding agent.

[Install Workbench](https://canonic.sh/workbench/install/) · [Preview your first page](https://canonic.sh/workbench/docs/getting-started/) · [Browse the guides](https://canonic.sh/workbench/docs/)

## Quickstart

<a id="setup"></a>
<a id="requirements"></a>

### Install

Workbench needs VS Code 1.123 or later, or a compatible editor. Your project
supplies the frameworks your previews use. Linux packages target Ubuntu
22.04 LTS or later.

With the VS Code `code` command on your PATH, run the following.

```sh
code --install-extension canonic.canonic-workbench
```

You can also install **Canonic Workbench** from the
[Visual Studio Marketplace](https://marketplace.visualstudio.com/items?itemName=canonic.canonic-workbench)
or use the [installation guide](https://canonic.sh/workbench/install/) to choose
a VSIX for your editor and platform.

Screenshots, handoffs, and image and PDF exports need the
[browser runtime](https://canonic.sh/workbench/docs/extension/#the-browser-runtime).
Check its platform requirements when choosing a download.

### Preview a page

Open a folder in VS Code. Choose **Workbench → Start designing… → Create
your first page**. Edit the heading in `welcome.html` and save. Switch from
**Today** to **Complete** on the canvas.

You can also open an existing HTML file, connect component previews or open
a configured project directly. See [Your first Workbench page](https://canonic.sh/workbench/docs/getting-started/).

## Page sources

- [Pages and scenarios](https://canonic.sh/workbench/docs/pages-and-scenarios/)
  shows how to list HTML pages and define alternate states.
- [TypeScript previews](https://canonic.sh/workbench/docs/workbench-previews/)
  explains how to render components from your code with named inputs.
- [Lenses](https://canonic.sh/workbench/docs/lenses/) and
  [Storybook](https://canonic.sh/workbench/docs/storybook/) show how to
  compare a page with its implementation.

## Guides

<a id="features"></a>

- [Using the canvas](https://canonic.sh/workbench/docs/canvas/) covers device
  widths, zoom, and navigation.
- [Annotations and handoff](https://canonic.sh/workbench/docs/annotations-and-handoff/)
  shows how to share a marked-up page and screenshot with an agent.
- [Agent tools](https://canonic.sh/workbench/docs/agent-tools/) covers inspecting
  and capturing pages through MCP and the CLI.
- [Configuration reference](https://canonic.sh/workbench/docs/configuration/)
  lists the supported `workbench.yaml` keys.
- [Troubleshoot Workbench](https://canonic.sh/workbench/docs/troubleshooting/) helps
  diagnose missing pages, previews, and screenshots.

## Commands

Use **Workbench: Open Canvas** from the VS Code Command Palette. Use
**Workbench: Refresh Pages** after adding preview files, or
**Workbench: Show Log** to inspect an error. See the
[command reference](https://canonic.sh/workbench/docs/extension/#commands) and
[standalone browser setup](https://canonic.sh/workbench/docs/extension/#running-without-vs-code).

## License

Canonic is proprietary. See [LICENSE](LICENSE).

`ui/legacy/modern-screenshot.js` is vendored from
[modern-screenshot](https://github.com/qq15725/modern-screenshot) (MIT, ©
qq15725).

The server includes an unmodified copy of
[axe-core](https://github.com/dequelabs/axe-core) 4.14.1 (© Deque Systems,
Inc.), under the [Mozilla Public License 2.0](https://mozilla.org/MPL/2.0/).
Its source is available from that repository.

The bundled Node includes its license in `server/node/runtime/runtime.tar.gz`,
preserved where it is unpacked. The browser runtime is built on the Chromium
Embedded Framework (BSD) and Chromium. Its archive, which Workbench downloads
from the `workbench-runtime` GitHub release for its version, carries the CEF license in `Contents/Resources/CEF-LICENSE.txt` and Chromium's
third-party credits in `Contents/Resources/CREDITS.html`.
