// Use the real SDK installer. Keep all raw errors in the isolated
// process. Only write a fixed set of diagnostic categories to its home.
import { OpenCode as sdk } from "@opencode/sdk"
import { writeFileSync } from "node:fs"
import { inspect } from "node:util"
import { join } from "node:path"

function emit(entry) {
  if (!entry.message.includes("failed to load plugin")) return
  const text = inspect(entry.cause, {
    depth: 15, showHidden: true, customInspect: false, maxStringLength: 8192,
  }).toLowerCase()
  const categories = process.env.AGENT_KIT_INSTALL_TAGS.split("|")
  const found = categories.filter(key => text.includes(key))
  writeFileSync(join(process.env.HOME, "install-diagnostic"), found.join("|"))
}

export const OpenCode = {
  create(options) { return sdk.create({ ...options, log: { level: "warn", emit } }) }
}
