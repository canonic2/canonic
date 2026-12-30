// Runs in a different child from the plugin that registers "notes".
export default {
  id: "reader",
  async setup(ctx) {
    const notes = ctx.rpc({
      id: "notes", methods: { lookup: {}, dispose: {}, flush: {} }, events: { edited: {} }
    })
    const received = []
    const stop = notes.events.on("edited", event => received.push(event.data.name))
    await ctx.session.hook("context", async event => {
      if (event.stop) stop()
      if (event.method) {
        try {
          event.result = await notes[event.method](event.input)
          if (event.method === "flush") event.flushed = event.result === undefined
        }
        catch (error) { event.error = { type: error.type, message: error.message, data: error.data } }
      }
      event.received = [...received]
    })
  }
}
