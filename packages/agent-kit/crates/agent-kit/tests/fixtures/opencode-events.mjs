export default {
  id: "example.events",
  async setup(ctx) {
    const controller = new AbortController()
    const one = ctx.event.subscribe({ types: ["config.updated"], signal: controller.signal })
    const both = ctx.event.subscribe()
    await ctx.session.hook("context", async event => {
      if (event.read) event.first = (await one.next()).value
      if (event.second) event.next = (await both.next()).value
      if (event.stop) controller.abort()
    })
    return () => controller.abort()
  }
}
