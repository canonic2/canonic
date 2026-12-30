// Only the offline check loads this private fixture.
import { appendFileSync } from "node:fs";
import { join } from "node:path";

export default function register(pi) {
  const record = (item) => appendFileSync(join(process.env.HOME, "observed.jsonl"), JSON.stringify(item) + "\n");
  let pending;
  pi.registerCommand("menu-check", {
    description: "Observe precedence over a prompt template",
    handler: async (args) => record({ menu: args }),
  });
  pi.registerCommand("git/hello", {
    description: "Observe the arguments of a grouped command",
    handler: async (args) => record({ command: args }),
  });
  pi.registerCommand("agent-kit-context", {
    description: "Mark the next message's history boundary",
    handler: async (args) => {
      pending = args.split(" ").map(Number);
    },
  });
  pi.on("input", async ({ text }) => {
    const [start, length] = pending ?? [0, text.length];
    pending = undefined;
    record({ valid: length === text.length, history: text.slice(0, start), input: text.slice(start) });
    return { action: "handled" };
  });
  pi.on("session_before_fork", async (event, context) => {
    if (event.entryId !== "33333333" || event.position !== "before") {
      throw new Error("Unexpected test fork");
    }
    const accepted = await context.ui.confirm("Fork this test session?", "Check the retained draft.");
    return { cancel: !accepted };
  });
}
