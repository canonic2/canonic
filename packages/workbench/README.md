# Canonic Workbench

A VS Code extension that renders a project's pages on one canvas at device
widths: HTML pages, TypeScript component previews, Storybook stories, and
running apps. You can draw annotations on a page and copy them, with a
screenshot, as a prompt for a coding agent.

A project is configured by `workbench.yaml` or `.config/workbench.yaml`. The
extension runs a local server and serves the pages from your project.

Documentation: <https://canonic.sh/workbench/docs/>

## Requirements

- VS Code 1.123 or later.
- Linux packages target Ubuntu 22.04 LTS or later (glibc 2.35 baseline).
- Screenshots, handoffs, and PDF and image exports use Workbench's browser
  runtime, which this release ships only in the Intel macOS (`darwin-x64`)
  package and which needs macOS 15 or later.
- The frameworks your previews use (React, Vue, Astro, React Native Web) come
  from your project.

See [The VS Code extension](https://canonic.sh/workbench/docs/extension/) for
the server, its ports, the browser runtime, and workspace trust.

## Setup

1. Install the extension from the
   [Visual Studio Marketplace](https://marketplace.visualstudio.com/items?itemName=canonic.canonic-workbench)
   or a [release VSIX](https://github.com/canonic2/canonic/releases). See
   [Verify a VSIX download](https://canonic.sh/workbench/docs/extension/#verify-a-vsix-download)
   for Linux signatures.
2. Create `pages/sign-in.html` in your project:

   ```html
   <!doctype html>
   <html lang="en">
     <meta charset="utf-8">
     <title>Sign in</title>
     <style>
       body { font: 16px system-ui; padding: 32px; }
       .error { display: none; color: #b91c1c; }
       html[data-wb-scenario="error"] .error { display: block; }
     </style>
     <body>
       <h1>Sign in</h1>
       <p class="error">Wrong password. Try again.</p>
       <label>Email <input type="email"></label>
       <button>Continue</button>
     </body>
   </html>
   ```

3. Add `workbench.yaml` to the project root:

   ```yaml
   name: Acme

   collections:
     - name: Pages
       items:
         - label: Sign in
           src: pages/sign-in.html
           scenarios:
             - id: default
               label: Default
             - id: error
               label: Wrong password
   ```

4. Open the folder in VS Code and select **Workbench** in the activity bar.
   Select **Sign in**, then switch to **Wrong password** to reveal the error text.

A project that only uses TypeScript previews needs just `name: Acme`; the
previews supply the pages. See
[Getting started](https://canonic.sh/workbench/docs/getting-started/).

For a canvas in your browser without an open editor, use `workbench start`.
See [The Workbench command](https://canonic.sh/workbench/docs/extension/#the-workbench-command).

## Page sources

- **TypeScript previews**: `*.workbench.ts` and `*.workbench.tsx` files in the
  project, outside hidden folders, `node_modules`, and build output. Built-in adapters for HTML, React, Vue, Astro, and
  React Native Web, or your own. Each preview has named scenarios, input
  controls, an action log, and docs. For types, install
  `@canonic2/workbench` as a dev dependency. See
  [TypeScript previews](https://canonic.sh/workbench/docs/workbench-previews/).
- **HTML pages** listed in `workbench.yaml`. A page's scenarios are selected
  through `html[data-wb-scenario]`. See
  [Pages and scenarios](https://canonic.sh/workbench/docs/pages-and-scenarios/).
- **Implementations**, shown as lenses next to a page's design: Storybook
  stories or URLs on a dev server or staging. See [Lenses](https://canonic.sh/workbench/docs/lenses/).

## Features

- Sizes: fit, laptop, mobile, or a resizable artboard, with zoom, pan, and a
  recenter button to bring the artboard back into view.
- Annotations: drawing, arrows, shapes, text, and comments. The camera button saves
  a JPEG.
- Handoff: saves the screenshot to `.canonic/.handoffs/` (ignored) and copies
  a prompt to the clipboard. After copying, the canvas clears the captured
  annotations and reports any it could not clear.
- Actions are off by default: clicking a link or submitting a form on a
  page is logged instead of followed.
- Several spaces in one window, such as a product and its design system.
- Design-system export: a ZIP with each page's source files, reference
  screenshots, and a standalone viewer for the TypeScript previews. See
  [Design-system export](https://canonic.sh/workbench/docs/design-system-export/).
- Errors from the canvas, capture, server, and handoffs go to the
  **Workbench** output log, not into the project.
- Agent tools render and inspect pages through MCP and the `workbench` CLI.
  Apps-capable chat hosts can show screenshot previews with zoom and explicit
  refresh. See
  [Agent tools](https://canonic.sh/workbench/docs/agent-tools/).
- The MCP server also serves the bundled `canonic-workbench` workflow as a
  skill and Markdown resource; the client controls skill loading and approval.

## Commands

| Command | Does |
| --- | --- |
| `Workbench: Open Canvas` | Opens the canvas in an editor tab |
| `Workbench: Open Canvas in Browser` | Opens the canvas in your browser |
| `Workbench: Copy Canvas URL` | Copies the canvas address |
| `Workbench: Refresh Pages` | Re-reads the config and finds TypeScript previews again |
| `Workbench: Switch Space…` | Switches to another space |
| `Workbench: Add Space…` | Adds a space from elsewhere on disk |
| `Workbench: Show Log` | Shows the Workbench log |

## License

Canonic is proprietary; all rights reserved. See [LICENSE](LICENSE).

`ui/legacy/modern-screenshot.js` is vendored from
[modern-screenshot](https://github.com/qq15725/modern-screenshot) (MIT, ©
qq15725).

The bundled Node includes its license in `server/node/runtime/runtime.tar.gz`,
preserved where it is unpacked. The browser runtime is built on the Chromium
Embedded Framework (BSD) and Chromium: its archive, `runtime/package/runtime.tar.gz`,
carries CEF's license (`Contents/Resources/CEF-LICENSE.txt`) and Chromium's
credits with every third-party license it includes
(`Contents/Resources/CREDITS.html`), preserved where it is unpacked.

Downloads and release notes: <https://github.com/canonic2/canonic/releases>.
