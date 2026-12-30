export default {
  id: "notes",
  async setup(ctx) {
    const { storage } = ctx
    if (ctx.options.write) {
      if (await storage.get("cache/one") !== undefined) throw Error()
      await storage.set("cache/two", { signal: "literal" })
      await storage.set("other", 42)
      await storage.set("cache/one", null)
      await storage.remove("other")
    }
    if (await storage.get("cache/one") !== null || await storage.get("other") !== undefined) throw Error()
    const first = await storage.scan({ prefix: "cache/", limit: 1 })
    const last = await storage.scan({ prefix: "cache/", after: first.next })
    if (first.entries.length !== 1 || first.entries[0].value !== null ||
        first.next !== "cache/one" || last.next !== undefined ||
        last.entries.length !== 1 || last.entries[0].value.signal !== "literal") throw Error()
    let blocked = 0
    for (const options of [
      { prefix: "cache/", after: "other" }, { prefix: "", limit: 3 }, { prefix: "", limit: 0 }
    ]) {
      try { await storage.scan(options) } catch { blocked++ }
    }
    if (blocked !== 3) throw Error()
  }
}
