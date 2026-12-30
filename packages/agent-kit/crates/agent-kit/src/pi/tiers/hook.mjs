// A Pi request hook. The host writes the rule atomically between turns.
import { readFileSync } from "node:fs";

export default function install(pi) {
  pi.on("before_provider_request", ({ payload }, { model }) => {
    if (!model || !payload || typeof payload !== "object" || Array.isArray(payload)) return;
    const rule = JSON.parse(readFileSync(selectionFile, "utf8"));
    if (rule === null || rule.provider !== model.provider ||
        rule.model !== model.id || rule.api !== model.api) return;
    if (payload.model !== undefined && payload.model !== rule.model) return;
    if (rule.field === "speed" && rule.tier === "fast" && model.api === "anthropic-messages") {
      return { ...payload, speed: "fast" };
    }
    if (rule.field === "service_tier" && typeof rule.tier === "string" && rule.tier !== "default") {
      return { ...payload, service_tier: rule.tier };
    }
  });
}
