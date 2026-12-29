# Serve new work while earlier generations drain

Use `generations::Pool` when an application can serve independent workflows on
different implementation processes concurrently. Keep shared mutable state in
its existing exclusive owner. Selecting a new application process does not
transfer a writer lease, adopt a resource or authorize another state writer.

The pool starts with an authenticated ready `Backend`. Before launching another
process, call `prepare` to reserve a capacity slot. Authenticate the process and
check its protocol and application declarations, then publish it through that
reservation. The previous process immediately enters `Draining`; new independent
calls enter the successor. Use the separate `worker::Supervisor` when retirement
and activation must be exclusive.

`admit` returns a call bound to its exact process. Keep it through response
delivery and uncertain settlement. A call can create a `Hold` for a workflow or
resource that outlives its reply. Bind that hold to the product's exact handle;
its `admit` method sends continuations to the original process while it drains.
Holds provide lifetime accounting, not authorization. Validate answers and
current authority in the product handler.

Call `reap` to retire idle draining processes. A backend must prove graceful
cleanup and exit; failure retains the process and its capacity slot for retry.
The pool never force-stops work to make an update fit. Status reports process
phases and call/hold counts. Process limits include preparing candidates and
failed cleanup. When capacity is full, retain only the latest installation
selection in the product observer and launch it after capacity becomes free.

Close independent admission with `close`. Origin-bound continuations remain
routable so existing work can settle. Releasing a call or hold asserts that its
obligation ended; an RPC error alone does not establish that. The native adapter
also needs an independent owner-loss channel and an exact cleanup policy: Rust
guard accounting is not a substitute for process containment.

Preparation errors return the still-owned backend. Clean it up positively, or
retain it for cleanup; never discard a native handle because publication failed.
Do not drop a preparation reservation while a launched process remains outside
the pool without another explicit owner. `Backend` callbacks run outside pool
locks. Callbacks must bound I/O by their supplied deadline.
