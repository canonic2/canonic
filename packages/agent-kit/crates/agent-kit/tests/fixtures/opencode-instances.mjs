import { appendFile } from "node:fs/promises"

export default {
  key: session => session.id,
  async configure(key) {
    return { plugins: [{
      id: "local-instance",
      async setup() {
        await appendFile("instance-keys", key + "\n")
      }
    }] }
  }
}
