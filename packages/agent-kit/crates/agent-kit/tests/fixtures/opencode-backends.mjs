export default {
  id: "providers",
  async setup(ctx) {
    let calls = 0
    await ctx.vcs.transform(editor => {
      editor.add({
        id: "local", name: "Local",
        info: scope => ({ branch: { current: scope.worktree } }),
        branches: () => [], status: () => [],
        diff: input => [input],
        init: (_scope, { signal }) => signal.throwIfAborted()
      })
      editor.default.set("local")
    })
    await ctx.websearch.transform(editor => {
      editor.add({
        id: "search", name: "Local index",
        execute: ({ query }, { signal }) => {
          signal.throwIfAborted()
          return [{ title: query, url: "https://example.com/", content: "reply", time: {} }]
        }
      })
      editor.default.set(false)
    })
    function strategy(id) {
      return {
        id,
        create({ directory }) { return { directory } },
        list(root) { return [{ type: "root", directory: root }] },
        remove({ force }) {
          calls++
          if (!force) throw Object.assign(new Error("private conflict"), { forceRequired: true })
        }
      }
    }
    await ctx.worktree.transform(editor => editor.add(strategy("saved")))
    const temporary = await ctx.worktree.transform(editor => editor.add(strategy("new")))
    await ctx.session.hook("context", async event => {
      event.removals = calls
      if (event.close) await temporary.dispose()
      if (event.reload) await ctx.worktree.reload()
    })
  }
}
