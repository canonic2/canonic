// Use Pi's actual loader and event dispatcher. Provide only synthetic
// model context. The test needs neither a registry nor a model transport.
import { createInterface } from "node:readline";
import { pathToFileURL } from "node:url";

const send = value => process.stdout.write(JSON.stringify(value) + "\n");
const [sdk, extension] = process.argv.slice(2);
let step = "import";
try {
  const { discoverAndLoadExtensions, ExtensionRunner, SessionManager } =
    await import(pathToFileURL(sdk));
  const root = process.cwd();
  step = "load";
  const loaded = await discoverAndLoadExtensions([extension], root, process.env.PI_CODING_AGENT_DIR);
  if (loaded.errors.length || loaded.extensions.length !== 1) throw new Error();
  step = "bind";
  let model;
  const runner = new ExtensionRunner(
    loaded.extensions, loaded.runtime, root, SessionManager.inMemory(root), undefined,
  );
  runner.bindCore({}, { getModel: () => model });
  if (!runner.hasHandlers("before_provider_request")) throw new Error();
  send({ ready: true });
  step = "request";
  for await (const line of createInterface({input:process.stdin})) {
    const request = JSON.parse(line);
    model = Object.freeze(request.model);
    const payload = Object.freeze(request.payload);
    send({ payload: await runner.emitBeforeProviderRequest(payload) });
  }
} catch {
  send({ failed: step });
  process.exitCode = 1;
}
