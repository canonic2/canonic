// These are already parsed parts. Transport headers, framing, authentication
// and path canonicalization are handled separately by the application.
const parts = ["params", "query", "headers"]
const fields = new Set([...parts, "contentType", "payload", "tail"])

function requests(Schema, endpoint) {
  const contentTypes = Object.freeze([...endpoint.payload.keys()])
  const wildcard = endpoint.path.endsWith("/*")

  function convert(codec, input) {
    try {
      if (input === null || typeof input !== "object" || Array.isArray(input) ||
          Object.keys(input).some(key => !fields.has(key))) throw Error()
      const output = {}
      const apply = (schema, value) => codec(schema, { onExcessProperty: "error" })(value)
      for (const key of parts) {
        if (endpoint[key]) output[key] = apply(endpoint[key], input[key] === undefined ? {} : input[key])
        else if (input[key] !== undefined) throw Error()
      }

      if (wildcard) {
        if (typeof input.tail !== "string") throw Error()
        output.tail = input.tail
      } else if (input.tail !== undefined) throw Error()

      if (contentTypes.length === 0) {
        if (input.payload !== undefined || input.contentType !== undefined) throw Error()
      } else {
        const type = input.contentType === undefined && contentTypes.length === 1
          ? contentTypes[0] : input.contentType
        const payload = endpoint.payload.get(type)
        if (!payload || payload.encoding._tag === "Stream" || payload.encoding._tag === "Multipart") throw Error()
        const members = payload.schemas
        output.payload = apply(members.length === 1 ? members[0] : Schema.Union(members), input.payload)
        output.contentType = type
      }
      return output
    } catch {
      throw Error("Invalid OpenCode request")
    }
  }

  return {
    contentTypes,
    decodeRequest: input => convert(Schema.decodeUnknownSync, input),
    encodeRequest: input => convert(Schema.encodeUnknownSync, input)
  }
}

// Reflect the caller's version of @opencode/protocol. A route describes
// the operation's wire shape only. Keep authorization and I/O with the host.
export function contracts({ HttpApi, Schema, api }) {
  const routes = new Map()
  HttpApi.reflect(api, {
    onGroup() {},
    onEndpoint({ endpoint, successes, errors }) {
      const { method } = endpoint
      const path = endpoint.path.replace(/\/:([A-Za-z0-9_]+)/g, "/{$1}")
      const key = method + " " + path
      if (routes.has(key)) throw Error("Duplicate OpenCode route")
      const schemas = new Map()
      for (const variants of [successes, errors]) {
        for (const [status, members] of variants) {
          if (schemas.has(status) || !members.length) throw Error("Ambiguous OpenCode status")
          schemas.set(status, { schema: members.length === 1 ? members[0] : Schema.Union(members) })
        }
      }
      // HttpApi.reflect deliberately excludes streams from the buffered
      // success map. StreamSse instead publishes one codec per SSE frame.
      for (const member of endpoint.success) {
        if (member._tag !== "StreamSse") continue
        const status = Schema.resolveAnnotations(member)?.httpApiStatus ??
          Schema.resolveAnnotationsKey(member)?.httpApiStatus ?? 200
        if (schemas.has(status)) throw Error("Ambiguous OpenCode status")
        schemas.set(status, { schema: member.events, event: true })
      }
      const statuses = Object.freeze([...schemas.keys()].sort((a, b) => a - b))
      function convert(codec, status, value, event = false) {
        const entry = schemas.get(status)
        if (!entry) throw Error("Undeclared OpenCode status")
        if (Boolean(entry.event) !== event) throw Error("Wrong OpenCode response mode")
        if (status === 204) {
          if (value !== undefined) throw Error("Unexpected OpenCode body")
          return undefined
        }
        try {
          return codec(entry.schema)(value)
        } catch {
          throw Error("Invalid OpenCode representation")
        }
      }
      routes.set(key, Object.freeze({
        method, path, statuses,
        ...requests(Schema, endpoint),
        eventStatuses: Object.freeze(statuses.filter(status => schemas.get(status).event)),
        decodeEvent: (status, frame) => convert(Schema.decodeUnknownSync, status, frame, true),
        encodeEvent: (status, frame) => convert(Schema.encodeUnknownSync, status, frame, true),
        decode: (status, value) => convert(Schema.decodeUnknownSync, status, value),
        encode: (status, value) => convert(Schema.encodeUnknownSync, status, value)
      }))
    }
  })
  return Object.freeze({
    routes: () => [...routes.values()],
    route(method, path) {
      if (typeof method !== "string" || typeof path !== "string") throw Error("Invalid OpenCode route")
      const route = routes.get(method + " " + path)
      if (!route || route.method !== method || route.path !== path) throw Error("Unknown OpenCode route")
      return route
    }
  })
}
