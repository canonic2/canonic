# Your first Workbench page

For a first page in a new folder run `workbench setup --starter`. Add
`--no-agents` to skip registration.
Open the folder in VS Code and choose **Workbench → Pages → Welcome**. Edit
`welcome.html` to change the page. Existing manifests are preserved.

Open your first page on the Workbench canvas, switch its scenario and try an
annotation. The last two steps cover local files and adding a component preview.

## Before you begin

Use VS Code 1.123 or later, or an equivalent compatible fork. Choose a project
folder where you can add `workbench.yaml` and an example page.

## 1. Install the extension

In VS Code, search for **Canonic Workbench** in the Extensions view and click
**Install**, or install it from the
[Visual Studio Marketplace](https://marketplace.visualstudio.com/items?itemName=canonic.canonic-workbench).

For a manual install in Cursor, Windsurf, or another compatible editor,
choose the `.vsix` for the machine where the extension will run on the
[Workbench Install page](https://canonic.sh/workbench/install/):

| Computer | File |
| --- | --- |
| Mac with Apple silicon | `canonic-workbench-darwin-arm64.vsix` |
| Mac with Intel | `canonic-workbench-darwin-x64.vsix` |
| Windows | `canonic-workbench-win32-x64.vsix` |
| Windows on Arm | `canonic-workbench-win32-arm64.vsix` |
| Linux | `canonic-workbench-linux-x64.vsix` |
| Linux on Arm | `canonic-workbench-linux-arm64.vsix` |

Install it from the terminal:

```sh
code --install-extension canonic-workbench-darwin-arm64.vsix
```

Or open the Extensions view, choose **…** › **Install from VSIX…**, and pick the
file. Forks have the same menu, and their own command-line tool, such as
`cursor --install-extension`.

Each file bundles the Node its platform needs for TypeScript previews.
Screenshots, handoffs, and PDF and image exports need the
[browser runtime](extension.md#the-browser-runtime). You can follow the canvas
walkthrough without it.

If VS Code was already open on a project, run **Developer: Reload Window**
after installing, so running windows pick up the extension. To update or remove
it later, see [Updating](extension.md#updating) and
[Uninstalling](extension.md#uninstalling).

## 2. Write `workbench.yaml`

Create `workbench.yaml` at the root of your project. Every `src` is a path from
that root. Workbench looks for the file at the top of each folder open in
VS Code, so in a monorepo either put it at the repository root, or open the
folder that contains it; see [Projects in a subfolder](extension.md#projects-in-a-subfolder).

```yaml
name: Acme

collections:
  - name: Pages
    icon: file-text
    items:
      - label: Sign in
        src: pages/sign-in.html
        scenarios:
          - id: default
            label: Default
          - id: error
            label: Wrong password
```

- `name` titles the sidebar in a standalone browser and names
  [design-system exports](design-system-export.md).
- Each entry under `collections` is a **collection**, a button in the sidebar's
  collection list. `icon` is any [Lucide](https://lucide.dev/icons/) icon
  name, written in kebab-case.
- Each entry under `items` is a page: a `label` and the HTML file to show. A
  `src` ending in `.md` is a [Markdown page](docs-pages.md#a-markdown-page)
  instead: docs with live examples of your components. Any page can also have
  docs, with `docs`.
- `scenarios` lists variations of one page. The first is the page as written.

The [configuration reference](configuration.md) lists every key.

## 3. Make the page answer to its scenario

Create `pages/sign-in.html` in the same project. The YAML names the scenarios,
and this file uses `data-wb-scenario` to show the error state:

```html
<!doctype html>
<html lang="en">
  <head>
    <meta charset="utf-8">
    <title>Acme sign in</title>
    <style>
      .alert { display: none; }
      html[data-wb-scenario="error"] .alert { display: block; }
    </style>
  </head>
  <body>
    <h1>Sign in</h1>
    <label>Password <input type="password"></label>
    <p class="alert">That password isn't right.</p>
  </body>
</html>
```

Workbench sets the root attribute when it serves the page. See the
[live scenario comparison](pages-and-scenarios.md#1-css-keyed-off-the-root)
for the two rendered states and the other ways to vary the markup.

## 4. Open the canvas

Open the project folder in VS Code. When a folder contains `workbench.yaml` (or
[`.config/workbench.yaml`](configuration.md#where-the-file-lives)), the
**Workbench** icon appears in the activity bar. Its view, the sidebar, shows
your collections and pages where a file tree usually goes.

Pick a page, or run **Workbench: Open Canvas** from the Command Palette. The
canvas opens in an editor tab and shows the page on an artboard at a real
device width.

1. Pick **Sign in › Default**. The heading and password field appear.
2. Pick **Wrong password**. The error message appears below the field.
3. Return to **Default**. The message disappears.

If **Sign in** is missing or blank, check that `pages/sign-in.html` exists
relative to the project folder and that the folder is trusted. If both
scenarios look the same, check the `error` ID in the YAML and CSS. See
[scenario troubleshooting](troubleshooting.md#scenarios-dont-show-or-dont-change-anything).

Once both states work, try the canvas controls:

- Use the size switcher in the top bar for **Laptop**, **Mobile**, a
  **Resizable** artboard, or **Fit**.
- Draw on the page with the annotation tools in the toolbar at the bottom.
  With the browser runtime available, select **Copy handoff** to save a
  screenshot and copy a prompt describing your annotations. Paste the prompt
  into a conversation with a coding agent.

Workbench also lists any [TypeScript previews](workbench-previews.md) and
[Markdown pages](docs-pages.md#declare-a-markdown-page-in-a-definition) defined in
`*.workbench.ts` and `*.workbench.tsx` files, once you trust the workspace.
Step 6 adds a preview.

In VS Code, saving `workbench.yaml` or `workbench.local.yaml` rebuilds the
sidebar and refreshes the canvas. **Workbench: Refresh Pages** does the same
on demand. In a standalone browser, reload the page.

## 5. Ignore the files that belong to one machine

Add these to `.gitignore`:

```gitignore
workbench.local.yaml
.canonic/.handoffs/
```

- `workbench.local.yaml` beside your manifest holds overrides for your machine,
  such as a dev server's port or where another repository is checked out. See
  [Local overrides](configuration.md#local-overrides).
- `.canonic/.handoffs/` holds the screenshots that handoffs save.

The canvas also writes the selected manifest when you save changes through
**Configure pages** or the size editor. See
[Files and network access](extension.md#files-and-network-access).

## 6. Preview a component from your code

Design pages show what a page should look like. A TypeScript preview renders
the component from your source in named scenarios. In a React project, use a
`src/Button.tsx` that exports `Button` with `label` and `disabled` props. Add
`src/Button.workbench.ts` next to it:

```ts
import { definePreview } from '@canonic2/workbench';

export default definePreview({
  id: 'components/button',
  title: 'Components/Button',
  adapter: 'react',
  source: { entry: './Button.tsx', export: 'Button' },
  inputs: { label: 'Continue', disabled: false },
  scenarios: {
    default: {},
    disabled: { inputs: { disabled: true } },
  },
});
```

Run **Workbench: Refresh Pages**. A **Button** preview appears under
**Components**, with **Default** and **Disabled** scenarios, rendered with your
project's own React. Workbench supplies `@canonic2/workbench` when it compiles
the file; to type-check it, run `npm install --save-dev @canonic2/workbench`
(see [Types](workbench-previews.md#types)). Other frameworks work
the same way; each has its own guide: [React](react.md),
[React Native Web](react-native-web.md), [Vue](vue.md), [HTML](html.md), and
[Astro](astro.md). For anything else, see [Custom adapters](custom-adapters.md).
For a complete example in a project without React, use
[Preview a component with HTML](html.md#preview-a-component).

## Removing Workbench from a project

Delete `workbench.yaml` and `workbench.local.yaml`, along with any
`.workbench.ts` and `.workbench.tsx` files, `workbench.config.ts`, and
`workbench-env.d.ts` you added, and the `.canonic/.handoffs/` folder. Your
pages contain nothing Workbench-specific beyond optional scenario attributes and
CSS, which are inert without it. To remove the extension itself, see
[Uninstalling](extension.md#uninstalling).

## Next steps

- Add controls, hooks, and other frameworks to previews:
  [TypeScript Workbench previews](workbench-previews.md).
- Learn the canvas's controls and shortcuts: [Using the canvas](canvas.md).
- Hand an annotated page to your agent:
  [Annotations and handoff](annotations-and-handoff.md).
- Give pages more scenarios and choose their sizes:
  [Pages and scenarios](pages-and-scenarios.md).
- Document components in Markdown with live examples:
  [Docs](docs-pages.md).
- Show the same page as it runs on your dev server:
  [Lenses and URL implementations](lenses.md).
- Use your Storybook: [Storybook](storybook.md).
- Open the canvas in a browser without VS Code: [Running without VS Code](extension.md#running-without-vs-code).
- Connect a coding agent to inspect and capture pages: [Agent tools](agent-tools.md#connect-an-agent).
