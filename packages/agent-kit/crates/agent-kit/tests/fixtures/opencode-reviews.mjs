export default {
  id: "example.reviews",
  async setup(ctx) {
    const sessionID = "ses_peer"
    await ctx.session.hook("context", async event => {
      const form = await ctx.session.form.create({
        sessionID, title: "Region", fields: [{ key: "region", type: "string" }]
      })
      event.form = form.id
      const [pending] = await ctx.session.form.list({ sessionID })
      event.pending = pending.id
      const [permission] = await ctx.permission.list({ sessionID })
      const request = await ctx.permission.get({ sessionID, requestID: permission.id })
      event.resource = request.resources[0]
      await ctx.permission.reply({ sessionID, requestID: request.id, decision: "once" })
      event.unavailable = typeof ctx.session.form.reply === "undefined"
    })
  },
}
