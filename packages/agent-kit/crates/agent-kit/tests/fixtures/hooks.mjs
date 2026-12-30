import { writeFile } from "node:fs/promises"

export default {
  id: "acme",
  async setup(ctx) {
    let count = 0
    await ctx.agent.transform(editor => {
      editor.update("review", agent => { agent.description = editor.get("build").description })
      editor.remove("build")
      editor.default("review")
    })
    await ctx.tool.hook("execute.before", event => { event.input.name += ctx.options.suffix })
    await ctx.tool.hook("execute.before", event => { event.input.name = event.input.name.toUpperCase() })
    await ctx.tool.transform(editor => {
      editor.add({
        name: "hello",
        description: "Fixture",
        input: {type:"object",properties:{name:{type:"string"}},required:["name"]},
        async execute(input, context) {
          ++count
          await context.progress({count})
          return {content:input.name}
        },
      })
    })
    return () => writeFile("unloaded", String(count))
  },
}
