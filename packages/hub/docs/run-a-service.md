# Run your first service

Serve a small HTML page from a Hub workspace. You’ll give the service a port,
check that it answers, read a request in its logs, and stop it when you’re done.
The same pattern applies to a development server your project already uses.

## Before you begin

- Use macOS with Python 3 available as `python3` on your PATH.
- Open the checkout from [Your first Hub workspace](getting-started.md#4-verify-the-checkout-and-goal)
  before removing it. You can also use another registered workspace where you
  can add example files. Run `hub status` there to check the workspace name.

## 1. Give the service something to serve

In the workspace checkout, create `site/index.html` with this content. Use a
fresh example directory if your project already has a `site/`.

```html
<!doctype html>
<meta charset="utf-8">
<title>Acme preview</title>
<h1>Hello from this workspace</h1>
```

## 2. Declare the service

In that checkout’s `hub.yml`, add the following configuration. If it already
has a version 2 configuration, add only the `preview` service under
`services`. If the selected file is `.config/hub.yml`, edit it there.
Set `cwd` to the directory you used in step 1. If `preview` or
`PREVIEW_PORT` is already in use, pick an unused name and update its
references throughout the example.

```yaml
version: 2
services:
  preview:
    kind: process
    cwd: site
    command: [python3, -m, http.server, --bind, "127.0.0.1", "${hub.ports.PREVIEW_PORT}"]
    ports:
      PREVIEW_PORT: {}
    ready:
      http: {url: "http://127.0.0.1:${hub.ports.PREVIEW_PORT}/"}
```

From the root of the workspace checkout, run `hub config check`. It should
report a valid configuration. Hub substitutes the assigned port into the
command and the readiness URL. Python serves files under `cwd` and listens
only on loopback. Hub marks the service ready after the HTTP check succeeds.

## 3. Open the page

Run the preview in the foreground.

```sh
hub process run preview
```

Leave that command running. In a second terminal in the same workspace
checkout, ask Hub for the listening address.

```sh
hub process url
```

Find `PREVIEW_PORT` in the output and open its address with `http://` in a
browser. The page should show **Hello from this workspace**. If no port
appears, check the first terminal for a startup or readiness error.

## 4. Read a request and stop the preview

From the second terminal, inspect the Python server’s recent request log.

```sh
hub process logs --service preview --stream stderr --tail 10
```

Look for a request to `/` with status `200`. The HTTP readiness check also
sends requests to `/`. Press Ctrl+C in the **first** terminal to stop the
execution. Run `hub process url` again and check that the preview endpoint
is gone.

## Try a command that depends on the service

Add a finite command to the same project configuration. If the file already
has a `commands` map, add the `preview-check` entry to it.

```yaml
commands:
  preview-check:
    depends_on: {preview: ready}
    command: [/usr/bin/curl, --fail, --silent, --show-error, --max-time, "5", "http://127.0.0.1:${hub.ports.PREVIEW_PORT}/"]
```

With the foreground preview stopped, run these from the workspace checkout.

```sh
hub config check
hub config plan preview-check
hub process run preview-check
```

Look for `preview` in the plan before you run the command. The `ready`
dependency tells Hub to start `preview`, wait for its HTTP
check, and make `PREVIEW_PORT` available to `preview-check`. On success
the command prints the HTML and exits zero. Hub releases this run's
service reference when the command finishes. If no other execution uses
the service, `hub process url` should show that the endpoint is gone again.

Keep the checkout edits to try another example, or follow
[Remove the example workspace](getting-started.md#5-remove-the-example-workspace)
and review what Hub will delete.

## Next steps

- [Run explicit targets](processes.md) to define dependencies, detach a
  service, or inspect a failed startup.
- [Record the check result on the workspace task](task.md#record-a-preview-check)
  so someone resuming the task can see what you verified.
- [Configure browser routes](routing.md) to give a service a stable local
  hostname across restarts.
- [Run a representative stack](stacks.md) to see native services and
  Docker Compose in two workspaces.
