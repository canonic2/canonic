// A reviewed allowlist, never a generic error serializer.
export default function project(error) {
  if (error?.type === "missing" && Number.isSafeInteger(error.data)) {
    return { retry: error.data }
  }
  if (error instanceof Error && error.message === "private credential") {
    return { reason: "rejected" }
  }
  return undefined
}
