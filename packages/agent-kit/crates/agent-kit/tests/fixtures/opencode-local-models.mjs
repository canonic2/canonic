// Only these in-memory discovery routes are available to the embedded core.
import { appendFileSync, readFileSync } from "node:fs"
const routes = JSON.parse(readFileSync(new URL("./models.json", import.meta.url), "utf8"))
const record = name => appendFileSync(new URL("./models.log", import.meta.url), name + "\n")

export default async function fetch(input, init) {
  const request = new Request(input, init)
  const url = new URL(request.url)
  const refuse = () => new Response(null, { status: 403 })
  if (url.origin !== "https://local.invalid") return refuse()
  if (request.headers.get("authorization") !== "Bearer synthetic-local") {
    record("authorization")
    return refuse()
  }
  let key = url.pathname
  if (key === "/ollama/api/show" && request.method === "POST") {
    key += "/" + (await request.json()).model
  } else if (request.method !== "GET") return refuse()
  if (!Object.hasOwn(routes, key) || url.search) {
    record("route")
    return refuse()
  }
  record(key)
  return Response.json(routes[key])
}
