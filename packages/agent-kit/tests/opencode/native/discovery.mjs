// Offline plugin. The search result and both reference descriptions
// are supplied locally and no repository is fetched.
import { Plugin } from "@opencode/plugin"
import { join } from "node:path"

export default Plugin.define({
  id: "discovery",
  async setup(ctx) {
    await ctx.reference.transform(editor => {
      editor.add("notes", { type: "local", path: join(process.cwd(), "docs") })
      editor.add("upstream", {
        type: "git", repository: "https://example.invalid/reference.git", branch: "release"
      })
    })
    await ctx.websearch.transform(editor => {
      editor.add({
        id: "fixture.search", name: "Fixture",
        async execute(input, context) {
          if (context.signal.aborted || input.query !== "sample term") throw Error("Unexpected query")
          return [{
            url: "https://example.invalid/result", title: "Sample", content: input.query,
            time: { published: 123 }
          }]
        }
      })
    })
  }
})
