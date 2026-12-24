// The SDK owns all subscriptions. The extra observer records only whether
// the OS delivered the edit to this process. It cannot trigger a refresh.
import { watch, writeFileSync } from "node:fs"
import { OpenCode as SDK } from "@opencode/sdk"

const stages = new Map([
  ["instructions rescanned", "rescan"],
  ["failed to activate instruction source", "source"],
  ["watcher callback failed", "callback"],
  ["failed to watch directory", "directory"],
  ["watcher backend not supported", "backend"],
  ["failed to subscribe", "subscription"],
  ["failed to reload plugins", "reload"],
  ["failed to load plugin", "load"],
])
const mark = name => writeFileSync("observed-" + name, "", { mode: 0o600 })

export const OpenCode = {
  create(options) {
    const guide = process.env.WATCH_GUIDE === "1"
    const observed = watch(guide ? "." : "panel", (_type, name) => {
      if (name === (guide ? "AGENTS.md" : "server.js")) mark("edit")
    })
    observed.on("error", () => mark("observer"))
    observed.unref()
    return SDK.create({ ...options, log: { emit({ message }) {
      const stage = stages.get(message)
      if (stage) mark(stage)
    } } })
  },
}
