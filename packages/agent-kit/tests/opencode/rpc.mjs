import { Rpc } from "@opencode/plugin/rpc"
const item = { type: "object", properties: { name: { type: "string" } }, required: ["name"], additionalProperties: false }
export default Rpc.define({
  id: "notes",
  methods: { lookup: { input: item, output: item, errors: { missing: { type: "integer" } } } },
  events: { edited: { schema: item } }
})
