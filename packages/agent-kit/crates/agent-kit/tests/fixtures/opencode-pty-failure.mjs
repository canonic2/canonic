// Return only fixed classifications from the disposable daemon test.
export default function project(error) {
  const message = String(error?.message ?? "")
  for (const [kind, pattern] of [
    ["protocol", /protocol|registration mismatch/i],
    ["sandbox", /EPERM|operation not permitted/i],
    ["permission", /EACCES|permission denied/i],
    ["socket", /socket|connect|ENAMETOOLONG/i],
    ["file", /ENOENT|no such file/i],
    ["launch", /spawn|not become ready/i],
    ["directory", /cwd|directory/i],
    ["deadline", /timed out/i],
    ["transport", /transport|unexpectedstatus/i],
  ]) {
    if (pattern.test(message)) return { kind }
  }
  return { kind: error?.service === "opencode-pty" ? "daemon" : "other" }
}
