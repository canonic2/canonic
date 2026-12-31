// An isolated application server. The wire contract in the generated
// client uses JSON Schema. This peer uses executable validators.
import { registry } from "../../../agent-kit-plugins/src/plugin/rpc.mjs"

function schema(valid) {
  return { "~standard": { validate: value => valid(value) ? { value } : { issues: [{}] } } }
}
const item = schema(value => typeof value?.name === "string")
const calls = registry(() => { throw Error("unexpected validator") }, () => {})
const rpc = calls.setup({ directory: "/work" })
await rpc.register({
  id: "notes",
  methods: { lookup: { input: item, output: item, errors: { missing: schema(Number.isSafeInteger) } } },
  events: {}
}, {
  lookup(input, context) {
    if (input.name === "missing") return context.error("missing", "private message", 3)
    if (input.name === "invalid") return context.error("missing", "private message", "3")
    if (input.name === "exception") throw Error("private details")
    return { name: input.name.toUpperCase() }
  }
})

export default async function serve(input) {
  const { status, body } = await calls.call({ id: "notes", method: "lookup", input })
  return Response.json(body, { status })
}
