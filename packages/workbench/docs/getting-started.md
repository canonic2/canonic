# Your first Workbench page

1. Install [Canonic Workbench](https://marketplace.visualstudio.com/items?itemName=canonic.canonic-workbench)
   in VS Code. For a manual install, choose the [VSIX for your platform](https://canonic.sh/workbench/install/).
2. Open a folder you trust. Select **Workbench** in the activity bar, then
   **Start designing… → Create your first page**.
3. Edit **Design checklist** in `welcome.html` beside the canvas and save.
   The page updates. Switch from **Today** to **Complete** and try another size.

That page is yours. Workbench creates a small `workbench.yaml` that lists it
and a `workbench-env.d.ts` for TypeScript. You can design with plain HTML and
CSS. Agent setup is [optional](agent-tools.md).

## Open existing work

- **Workbench project** — Open the folder containing `workbench.yaml` or
  `.config/workbench.yaml`. Select **Workbench** to see its pages. Pick the
  space in the switcher if the project has [several apps](spaces.md).
- **HTML** — Choose **Open an HTML file…** in **Start designing…** and pick
  a file inside your folder. Workbench lists the original. To add more
  pages, use **Configure pages** on the canvas.
- **Components** — Choose **Connect existing previews** to discover
  `.workbench.ts` and `.workbench.tsx` definitions. If you only have components,
  add a preview beside one using the example below. Use your project's
  usual dependencies. Workbench doesn't install them or run a package script
  to guess how your app starts.
- **Storybook** — [Connect a Storybook lens](storybook.md) to compare a
  design with a story. The design can open on its own.

## Start in a browser

With the [Workbench command](extension.md#the-workbench-command) on your path,
run these commands from the project folder and open the address it prints.

```sh
workbench setup
workbench start
```

In an empty folder, setup creates the same editable example. In an existing
project, setup lists a root `index.html` or `welcome.html` if present, or
leaves the new manifest ready for preview discovery. To choose another
file, use `workbench setup --page pages/home.html`. To start with the example
in a nonempty folder, use `workbench setup --starter`.

Setup preserves existing manifests and pages, including any edits to the
example. It restores missing authoring types. Use `--dry-run --json` to
see planned files. Keep [machine-specific overrides](configuration.md#local-overrides)
and `.canonic/.handoffs/` out of version control.

## Preview a component from your code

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

Choose **Button** under **Components**. Try **Default** and **Disabled**.
Workbench uses your project's React and supplies `@canonic2/workbench`
during compilation. Setup includes [authoring types](workbench-previews.md#types).
See the guides for [React](react.md),
[React Native Web](react-native-web.md), [Vue](vue.md), [HTML](html.md), and
[Astro](astro.md). For anything else, see [Custom adapters](custom-adapters.md).
For a complete example in a project without React, use
[Preview a component with HTML](html.md#preview-a-component).

## Removing Workbench from a project

Keep any pages, previews and handoffs you need. Remove only the Workbench
files you no longer want, including the manifest, local overrides and generated
`workbench-env.d.ts`. To remove the extension, see [Uninstalling](extension.md#uninstalling).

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
