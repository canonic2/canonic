// The embedded core writes its own isolated disk cache. A fresh process
// reads the next private response table for each restart.
import { appendFileSync, readFileSync } from "node:fs"
const data = JSON.parse(readFileSync(new URL("./skills.json", import.meta.url), "utf8"))
const record = label => appendFileSync(new URL("./skills.log", import.meta.url), label + "\n")

export default async function fetch(input, init) {
  const request = new Request(input, init)
  const url = new URL(request.url)
  if (url.origin !== "https://skills.invalid" || request.method !== "GET") {
    return new Response(null, { status: 403 })
  }
  if (!Object.hasOwn(data, url.pathname) || url.search || request.headers.has("authorization")) {
    record("unexpected")
    return new Response(null, { status: 403 })
  }
  record(url.pathname)
  const response = data[url.pathname]
  if (typeof response === "string") return new Response(response)
  return Response.json(response)
}
