// Only the in-process SDK fetches these documents. No network fallback.
export default async function fetch(input, init) {
  const request = new Request(input, init)
  if (request.method === "GET" && request.url === "https://config.invalid/.well-known/opencode" &&
      !request.headers.has("authorization")) {
    return Response.json({
      auth: { command: ["/bin/echo", "synthetic"], env: "EXAMPLE_LOGIN" },
      config: { commands: { "origin-test": { template: "inline", description: "inline" } } },
      remote_config: {
        url: "https://config.invalid/settings",
        headers: { Authorization: "Bearer {env:EXAMPLE_LOGIN}" }
      }
    })
  }
  if (request.method === "GET" && request.url === "https://config.invalid/settings" &&
      request.headers.get("authorization") === "Bearer synthetic") {
    return Response.json({
      config: { commands: { "origin-test": { template: "remote", description: "remote" } } }
    })
  }
  return new Response(null, { status: 403 })
}
