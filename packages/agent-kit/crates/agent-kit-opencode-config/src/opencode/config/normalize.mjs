// Run with an app-selected installation. No project discovery or expansion.
import { normalize } from "@opencode/core/config/normalize"

try {
  const chunks = []
  for await (const chunk of process.stdin) chunks.push(chunk)
  const input = JSON.parse(Buffer.concat(chunks).toString("utf8"))
  process.stdout.write(JSON.stringify(normalize(input)))
} catch {
  process.exitCode = 1
}
