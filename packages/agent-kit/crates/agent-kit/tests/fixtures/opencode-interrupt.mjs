// Coordinate with the parent through an admitted service so the tests
// do not race startup or depend on arbitrary delays.
export default {
  id: "interrupt",
  async setup(ctx) {
    async function wait(input, { signal }) {
      if (!input.wait) return input
      await ctx.storage.get(input.wait)
      if (!signal.aborted) {
        await new Promise(resolve => signal.addEventListener("abort", resolve, { once: true }))
      }
      try { await ctx.storage.get("late") } catch {}
      signal.throwIfAborted()
    }
    const schema = { type: "object" }
    await ctx.rpc.register({
      id: "gate", methods: { hold: { input: schema, output: schema } }, events: {}
    }, { hold: wait })
    await ctx.tool.transform(editor => editor.add({
      name: "hold", description: "Wait for interruption", input: schema,
      async execute(input, api) { return { output: await wait(input, api) } }
    }))
  }
}
