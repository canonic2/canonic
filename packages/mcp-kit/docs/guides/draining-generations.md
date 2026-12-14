# Route work to draining application generations

With `worker-process`, `worker::generations::Frontend` binds MCP requests to
concurrent application implementations through `stdio::Options::generations`.
Use either this mode or `Options::worker`, which performs exclusive cutover.
Both modes keep the host session, protocol streams, scheduler and capability
checks in the frontend.

Supply native adapters implementing `generations::Implementation` and a product
`Router`. The implementation owns the authenticated application process, its
private transport, actual handlers and origin-bound continuation proxies. The
router maps product handles and modern `requestState` values to their exact
`Origin`. An unknown continuation must refuse; it must not become independent
work on the latest process. The router receives the captured request-local
context, including the caller's actual capabilities.

The frontend reserves capacity before invoking the launch callback. Readiness
must authenticate the selected executable, native process and private channel.
Matching `Protocol` versions and the complete `Contract` establish the supported
backend, handle, result and broker declarations. Declare explicit product policy
and format versions in the contract; application source hashes are separate
artifact identity, not compatibility. The consumer owns release precedence and
must coalesce installation observations to the latest candidate while capacity
is unavailable.

The driver binds each call before queueing it. Publishing a compatible successor
does not wait for existing calls or approvals. A confirmation or elicitation
continuation retains the original process. For a workflow or native resource
that outlives its reply, use `Context::generation_origin`, bind that origin to
its validated product handle, and release it only after settlement. A shared
manager's availability does not prove which application owns a workflow.

Application failures never replay assignments. Uncertain execution retains an
obligation until the exact adapter's `settled` method positively proves it ended.
`reap` reconciles those observations and retires idle draining processes.
`status` reports process versions, phases, calls and holds. Failed candidate
cleanup retains native ownership and prevents further launches until resolved.

This mode keeps the existing complete broker contract: inline initialization,
admission policy and bundled resources remain frontend-owned. Native adapters
must support all result and interaction forms they expose, including modern
pending-input delivery/abandonment and resource publication. Moving a resident
handler clone into a generation object does not update that handler's code.
Use a reconnect when the broker contract itself changes.
