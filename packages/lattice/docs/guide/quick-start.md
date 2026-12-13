# Quick start

In this chapter you will build a task control that updates a status message
when you complete the task. To add Lattice to an application you already have,
see [Use Lattice in your own project](#use-lattice-in-your-own-project).

## Before you begin

You need **Chromium 133+** and **Node 24.12+** to run the example host. Other
browser engines are unsupported. Embedded browser hosts must also use Chromium
133+; Lattice ships no polyfills for missing APIs.

## 1. Run the existing examples

<a id="run-the-existing-examples"></a>

The examples live in the Canonic repository. Clone it and start the example host:

```sh
git clone --depth 1 https://github.com/canonic2/canonic.git
cd canonic
node packages/lattice/examples/serve.js
```

Open [the filters example](http://127.0.0.1:4177/examples/filters/). Type in one
field: the other fields and summary update with it. The Lock button disables
the fields. Tear down removes the view and ends its bindings.

The same host serves Lattice's source files, the task-list example and
[the guide tutorial](http://127.0.0.1:4177/examples/tutorial/). The tutorial runs
the component and keyed-row implementations introduced in later chapters;
their sources are in
[examples/tutorial](../../examples/tutorial/README.md).

## 2. Build your first page

<a id="build-your-first-page"></a>

Create `packages/lattice/examples/hello-lattice/index.html` and paste this page:

```html
<!doctype html>
<html lang="en">
  <head>
    <meta charset="utf-8" />
    <title>My first Lattice task</title>
    <script type="importmap">
      {
        "imports": {
          "@canonic2/lattice": "../../src/index.js"
        }
      }
    </script>
  </head>
  <body>
    <h1>Write the guide</h1>
    <label>
      <input id="done" type="checkbox" />
      Complete task
    </label>
    <p id="status" role="status"></p>

    <script type="module">
      import { createStore } from '@canonic2/lattice';

      const task = createStore({ done: false });
      const lifetime = new AbortController();
      const checkbox = document.getElementById('done');
      const output = document.getElementById('status');

      const done = { fields: ['done'], read: (state) => state.done };
      const status = {
        fields: ['done'],
        read: (state) => (state.done ? 'Complete' : 'In progress'),
      };

      task.watch(
        done,
        (value) => {
          checkbox.checked = value;
        },
        { signal: lifetime.signal },
      );

      task.watch(
        status,
        (value) => {
          output.textContent = value;
        },
        { signal: lifetime.signal },
      );

      checkbox.addEventListener(
        'change',
        () => {
          task.update({ done: checkbox.checked });
        },
        { signal: lifetime.signal },
      );

      window.addEventListener('pagehide', () => lifetime.abort(), { once: true });
    </script>
  </body>
</html>
```

With the example host still running, open
[hello-lattice](http://127.0.0.1:4177/examples/hello-lattice/).
You should see “In progress”. Check the box and the message becomes “Complete”.

The checkbox and status message each watch the value they need. The initial
callbacks run while the page is set up. Later, the change event updates state,
which delivers the new values synchronously.

The controller gives the listeners and watchers one lifetime. When the page
leaves, aborting it ends those subscriptions.

## Use Lattice in your own project

Install Lattice from npm in your application directory:

```sh
npm install @canonic2/lattice
```

A bundler resolves the package's exports on its own. For native browser modules,
serve the installed files and provide an import map, because a browser can't
resolve a package name by itself:

```html
<script type="importmap">
  {
    "imports": {
      "@canonic2/lattice": "/vendor/lattice/src/index.js",
      "@canonic2/lattice/collection": "/vendor/lattice/src/modules/collection/collection.js",
      "@canonic2/lattice/elements": "/vendor/lattice/src/modules/elements/elements.js"
    }
  }
</script>
```

These URLs are examples: your server must actually serve those files from
`node_modules/@canonic2/lattice/`. Put the
map before modules that use it. Each document, including an iframe, needs its
own import map.

## Next steps

- [State](state.md) explains the store behind the page and starts the guide.
- [Components](components.md) turns the task control into a reusable element.
- [API reference](../api/README.md) lists every function and option.
