// Offline discovery for the three installed gateway plugins. Record
// only approved route names and failure stages, never request headers.
import { appendFileSync, readFileSync } from "node:fs"
const routes = JSON.parse(readFileSync(new URL("./catalogs.json", import.meta.url), "utf8"))
const record = value => appendFileSync(new URL("./catalogs.log", import.meta.url), value + "\n")
const headers = {
  portkey: { authorization: "Bearer synthetic-portkey", "x-portkey-api-key": "synthetic-portkey" },
  bifrost: { "x-bf-vk": "synthetic-bifrost" },
  kong: { apikey: "synthetic-kong" },
}

export default async function fetch(input, init) {
  const request = new Request(input, init)
  const url = new URL(request.url)
  const refuse = () => new Response(null, { status: 403 })
  if (url.origin !== "https://catalog.invalid" || request.method !== "GET") return refuse()
  const route = url.pathname + url.search
  if (!Object.hasOwn(routes, route)) {
    record("route")
    return refuse()
  }
  const id = url.pathname.split("/")[1]
  const expected = headers[id]
  if (Object.entries(expected).some(([name, value]) => request.headers.get(name) !== value) ||
      (!expected.authorization && request.headers.has("authorization"))) {
    record(id + " authorization")
    return refuse()
  }
  record(route)
  return Response.json(routes[route])
}
