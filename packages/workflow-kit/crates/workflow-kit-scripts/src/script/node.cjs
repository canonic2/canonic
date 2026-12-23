;(async () => {
  const { tag, input } = JSON.parse(require("node:fs").readFileSync(0, "utf8"))
  const invoke = typeof main === "function" ? main : module.exports.main
  if (typeof invoke !== "function") throw new TypeError("Define main(input)")
  const value = await invoke(input)
  const result = JSON.stringify(value, (_, item) => {
    if ((typeof item === "number" && !Number.isFinite(item)) ||
        ["undefined", "function", "symbol"].includes(typeof item)) {
      throw new TypeError("main must return JSON")
    }
    return item
  })
  process.stdout.write(tag + result + "\n")
})().catch((error) => {
  console.error(error)
  process.exitCode = 1
})
