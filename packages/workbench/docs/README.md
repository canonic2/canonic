# Workbench documentation

Workbench is a VS Code extension for reviewing pages built from your project's
code. Open pages at device widths, compare them with their implementation, and
share a screenshot with annotations and a prompt for a coding agent.

## Get started

<a id="start-here"></a>

- [Your first Workbench page](getting-started.md) walks you through
  installation, your first `workbench.yaml`, and opening a page on the canvas.

## Work with pages

- [Pages and scenarios](pages-and-scenarios.md) explains how to define pages,
  add scenarios, and pick artboard sizes.
- [Using the canvas](canvas.md) covers the sidebar, top bar, zoom, and links.
- [Annotations and handoff](annotations-and-handoff.md) shows how to mark up a
  page and share the result with an agent.
- [Docs](docs-pages.md) shows how to document components in Markdown with live examples.
- [Layered images](layered-images.md) explains how to build covers and banners from photo, text and shape layers, how to find and change those layers and the artboards that hold them with commands, how to export the files a layered image ships, and how to show them on the canvas as pages of your project, where you and your agent select layers to point at them.
- [Several spaces](spaces.md) explains how to add and switch between spaces.

## Previews

- [TypeScript Workbench previews](workbench-previews.md) explains how to define,
  check, and export a preview.
- [Preview data, mocks, and actions](preview-data.md) covers props, providers,
  request mocks, and linked previews.
- [React previews](react.md) shows how to use providers, styles, and assets.
- [React Native Web previews](react-native-web.md) covers web-only files and native-module mocks.
- [Vue previews](vue.md) covers single-file components, plugins, slots, and events.
- [Astro previews](astro.md) covers server-rendered components and pages.
- [HTML previews](html.md) covers plain HTML, CSS, and scripts.
- [Custom adapters and compiler settings](custom-adapters.md) explains how to
  register another technology and configure the compiler.

## Connect your implementation

- [Lenses and URL implementations](lenses.md) shows how to compare a design
  with a development, staging, or live site.
- [Storybook](storybook.md) explains how to map pages to stories or import a Storybook.
- [Agent tools](agent-tools.md) shows how to inspect and capture pages through MCP or the CLI.

## Reference

- [workbench.yaml reference](configuration.md) lists supported keys, types, and defaults.
- [Design-system export](design-system-export.md) explains the contents of the ZIP and how to use it.
- [The VS Code extension](extension.md) covers commands, the server, runtime,
  files and network access, standalone use, and project manager recovery.
- [Troubleshoot Workbench](troubleshooting.md) helps diagnose missing pages, lenses, stories, or screenshots.
