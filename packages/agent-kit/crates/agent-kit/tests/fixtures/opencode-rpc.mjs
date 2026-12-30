const empty = { type: "object", additionalProperties: false }
const item = {
  type: "object",
  properties: { name: { type: "string" } },
  required: ["name"],
  additionalProperties: false
}

const emptyValue = {
  "~standard": {
    validate(value) { return value === undefined ? { value } : { issues: [{}] } }
  }
}
const contract = {
  id: "notes",
  methods: {
    lookup: { input: item, output: item, errors: { missing: item } },
    dispose: { input: empty, output: empty },
    flush: { input: emptyValue, output: emptyValue },
    echo: {
      input: {
        "~standard": {
          async validate(input) {
            return typeof input.name === "string"
              ? { value: { name: input.name.toUpperCase() } }
              : { issues: [{ message: "missing name" }] }
          }
        }
      },
      output: item
    }
  },
  events: { edited: { schema: item } }
}

export default {
  id: "rpc-test",
  async setup(ctx) {
    if (ctx.options.reserved) contract.methods.lookup.errors["rpc.private"] = empty
    let count = 0
    const registration = await ctx.rpc.register(contract, {
      async lookup(input, context) {
        if (context.signal.aborted) throw Error()
        if (input.name === "absent") throw context.error("missing", "No note", input)
        if (input.name === "other") return context.error("missing", "No note", {})
        if (input.name === "exception") throw Error("private plugin details")
        if (input.name === "bad") return undefined
        if (input.name === "wrong") return { name: 1 }
        if (input.name === "invalid-event") await registration.events.emit("edited", {})
        await registration.events.emit("edited", input)
        return { name: input.name + ":" + count }
      },
      echo(input) { return input },
      async flush() {},
      async dispose() {
        await registration.dispose()
        return {}
      }
    })
    const client = ctx.rpc(contract)
    client.events.on("edited", () => { count++ })
    const [a, b] = await Promise.all([client.echo({ name: "a" }), client.echo({ name: "b" })])
    if (a.name !== "A" || b.name !== "B") throw Error()
    await registration.events.emit("edited", { name: "setup" })
    return async () => {
      await registration.dispose()
      if (ctx.options.failClose) throw Error("private cleanup failure")
    }
  }
}
