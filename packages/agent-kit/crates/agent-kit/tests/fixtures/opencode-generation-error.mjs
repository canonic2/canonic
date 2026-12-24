// Limit diagnostics to classifications. Never return the message, body or model settings.
export default function project(error) {
  const known = ["InvalidRequestError", "ProviderRequestError", "ModelNotFoundError",
    "UnsupportedModelError", "ServiceUnavailableError", "UnauthorizedError"]
  const tag = known.find(name => name === error?._tag) ?? "unknown"
  const reason = ["authentication", "rate_limit", "content_filter", "invalid_request", "overloaded",
    "provider"].find(name => name === error?.reason)
  const status = Number.isInteger(error?.status) && error.status >= 100 && error.status < 600
    ? error.status : undefined
  return { tag, reason, status }
}
