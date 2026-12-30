# Rejoin an application after its worker restarts

Some applications can only be controlled by the process that launched them: the
native handle cannot move. Put that handle in a small helper process that runs
apart from your worker. If the worker crashes or is replaced, the helper keeps
the application for a bounded time, and the next worker regains control of that
exact application.

This works on macOS and Linux. On other platforms every entry point returns
`Unsupported`. Enable the feature to use it:

```sh
cargo add canonic-supervisor-kit --features rejoin
```

Use [a planned handover](live-handover.md) instead when the old worker is alive
to cooperate and its resources are files or sockets.

## How it works

| Part | Responsibility |
| --- | --- |
| Worker | Holds the root's `Lease`, starts the helper, records the launch, controls the application |
| Helper | Holds the native handle, a kernel lock for its whole life, and the recovery window |
| Record | Tells a later worker which helper to look for. It grants nothing by itself |

A slot is a key beneath a private root, such as one per profile. Slots do not
affect each other.

1. The worker starts the helper and calls `Registration::publish`. The helper
   launches the application, and the worker records both processes.
2. The worker checks the application and calls `Pending::arm`. Until then the
   helper ends the application if the worker disappears.
3. When an armed helper loses its worker, it opens the recovery window. A new
   worker acquires the lease and calls `Registration::rejoin`.
4. Each rejoin raises the controller generation. The helper disconnects the
   previous controller before it accepts the new one.
5. If nobody rejoins in time, the helper asks your code to stop the application
   through the handle it kept.

## Write the helper

Implement `Custody` with the original native handle. Never implement it by
looking up a process ID.

```rust,no_run
use canonic_supervisor_kit::{
    endpoint::Root,
    rejoin::{Custody, Helper, Options, Reason, Target},
};
use serde_json::{Value, json};
use std::{process::{Child, Command}, time::{Duration, Instant}};

struct Native(Child);

impl Custody for Native {
    fn running(&mut self) -> bool {
        matches!(self.0.try_wait(), Ok(None))
    }

    fn evidence(&mut self) -> Value {
        json!({"bundle": "com.example.acme"})
    }

    fn stop(&mut self, _: Reason, deadline: Instant) -> bool {
        // Ask politely here if the application supports it.
        let _ = self.0.kill();
        while Instant::now() < deadline {
            if matches!(self.0.try_wait(), Ok(Some(_))) {
                return true;
            }
            std::thread::sleep(Duration::from_millis(20));
        }
        false
    }
}

fn helper(root: &Root) -> Result<(), Box<dyn std::error::Error>> {
    let target = Target::new("default", "acme-policy-1")?;
    // Take the slot before launching, so a second helper never launches twice.
    let helper = Helper::start(root, target, Options::default())?;
    let child = Command::new("/Applications/Acme.app/Contents/MacOS/Acme").spawn()?;
    let pid = child.id();
    let report = helper.run(pid, &mut Native(child), &mut |report| {
        eprintln!("{:?} generation {}", report.outcome, report.generation);
    })?;
    eprintln!("finished: {:?}", report.outcome);
    Ok(())
}
```

Return true from `stop` only when the application has certainly exited. The
helper removes the record on that answer alone.

`run` calls your code on one thread, and requests wait while it does. Keep
`running` and `evidence` quick.

## Start and rejoin from the worker

Start the helper with `launch::Spawn::start_detached_from`. It gives the helper
its own session, so signals to the worker's process group miss it, and closes
the worker's other descriptors in it.

```rust,no_run
use canonic_supervisor_kit::{
    endpoint::Lease,
    rejoin::{Evidence, Failure, Registration, Session, State, Target},
};
use std::{process::Child, time::{Duration, Instant}};

fn expected(evidence: &Evidence) -> bool {
    evidence.detail["bundle"] == "com.example.acme"
}

/// `start` starts the helper. The caller reaps `helper` when it exits, also
/// after an error.
fn control(
    lease: &Lease,
    helper: &mut Option<Child>,
    start: impl FnOnce() -> canonic_supervisor_kit::Result<Child>,
) -> Result<Session, Box<dyn std::error::Error>> {
    let slot = Registration::new(lease, Target::new("default", "acme-policy-1")?)?;
    let deadline = Instant::now() + Duration::from_secs(60);
    // Return true here to give up early, for example on shutdown.
    let cancelled = || false;

    let mut found = slot.inspect()?;
    if let State::Stale(_) = found.state {
        // This succeeds only when the application is gone too.
        slot.retire()?;
        found = slot.inspect()?;
    }
    if let State::Eligible(_) = found.state {
        return Ok(slot.rejoin(deadline, &cancelled, expected)?);
    }
    if !found.vacant() {
        // Never launch a second application over one you cannot account for.
        return Err(Failure::Occupied.into());
    }
    let id = helper.insert(start()?).id();
    let pending = slot.publish(id, deadline, &cancelled)?;
    // Verify the application here, while dropping `pending` still ends it.
    Ok(pending.arm(deadline)?)
}
```

Hold the root's lease for as long as you use the session: it is what keeps a
second worker from taking over. The helper also refuses a successor when nobody
holds it.

The validator receives the recorded processes and fresh evidence from the
helper. Check whatever proves that this is the application you expect, such as
its signature and account. Nothing changes hands if it returns false.

## Use the session

| Call | Effect |
| --- | --- |
| `check` | Confirms that this session still controls a running application |
| `handoff` | Asks the helper to wait for a successor, and ends the session |
| `stop` | Stops the application through the helper's handle |
| Dropping it | Same as `handoff`, without the confirmation |

`stop` returns `Stopped` only when the helper confirmed it. `Unverified` means
that nobody confirmed it and the application may still be running. If the helper
answered that it could not confirm, the session still works and you can call
`stop` again. If the reply was lost, the session has ended: inspect the slot and
rejoin.

`Refused(Fenced)` means that a newer controller took over. The refused call had
no effect.

## Decide what to do with a slot

| `inspect` returns | Meaning | What to do |
| --- | --- | --- |
| `Absent`, vacant | Nothing registered | Launch |
| `Absent`, helper alive | An unarmed helper is starting or cleaning up | Wait |
| `Eligible` | The registered helper is alive | Rejoin |
| `Stale` | The helper is gone and its record is not | Call `retire`. If it returns `Running`, the application is running without a controller: tell the user |
| `Incompatible` | Another version wrote the record | Use that version to end the application |
| `Invalid` | The record is damaged, or belongs to another root, key, policy or process | Investigate before launching |

A dead helper takes the native handle with it, so a stale registration can never
be rejoined. `retire` forgets a record only after the helper's lock and process
and the recorded application are all gone. For an `Incompatible` or damaged
record it cannot identify the application, so check that yourself first.

The library never signals a recorded process ID, and never removes a file that
a record names.

## Outcomes for telemetry

`Report` holds an outcome, a generation and an elapsed time, and is safe to log.
Records and evidence are not: a record contains the launch secret.

| Outcome | Meaning |
| --- | --- |
| `Registered` | The first worker armed the helper |
| `Waiting` | The application has no controller, and the window is open |
| `Rejoined` | A successor took control |
| `Stopped` | A requested stop was confirmed |
| `TimedOut` | The window closed, and the cleanup was confirmed |
| `Aborted` | The launch was never armed, and the cleanup was confirmed |
| `Exited` | The application exited by itself |
| `Unverified` | An end was attempted but not confirmed |

## Limits

| Limit | Value |
| --- | --- |
| Key | 1–32 lowercase ASCII letters, digits or hyphens |
| Policy | 1–128 ASCII letters, digits, hyphens or underscores |
| Evidence | 4 KiB of JSON |
| Message | 8 KiB of JSON |
| Record | 4 KiB |
| One message, from its first byte, or from connecting for the first one | 2 seconds |

`Options` sets the helper's waits. The defaults are 30 seconds for startup and
for arming, 15 minutes for the recovery window, 10 seconds for a successor's
handshake and for cleanup, and one second between checks of the application.
Time spent asleep does not count, so the window can close later than the clock
on the wall suggests.

A successor's validation is part of its handshake. While a handshake runs, the
current controller's requests wait.

## What this protects against

The root directory and socket are private to your user, and both ends check the
other's user with the kernel. The worker also checks that the process at the
other end is the exact helper it recorded, by process ID and start time. Both
ends prove that they know the launch secret, with fresh random values on each
connection, so a recorded exchange cannot be replayed.

These checks stop accidents: reused process IDs, copied or restored roots,
mixed-up profiles, stale controllers and older software. They are not a boundary
between programs of the same user. Another program running as you can read the
record, and could also debug the helper or signal the application directly.

Losing the connection is what opens the recovery window. The helper notices once
every copy of the worker's end is closed, so do not pass the session's
descriptors to other processes.

## Protocol version 1

Use this section to write a helper in another language. The
[byte fixtures](rejoin-v1.json) contain every message, encoded, and a proof
example with its inputs.

### Files

All names derive from the root and key. The root is a directory with mode
`0700`, and every file has mode `0600` and belongs to the user.

| File | Written by | Purpose |
| --- | --- | --- |
| `rejoin-<key>.lock` | Helper | Exclusive `flock`, held for the helper's whole life. Never removed |
| `rejoin-<key>.sock` | Helper | `AF_UNIX` stream socket |
| `rejoin-<key>.json` | Worker | The record |
| `rejoin-<key>.new` | Worker | The record before it is complete |

A helper takes the lock before it creates the socket, and replaces only a socket
the user owns. The lock and socket must be close-on-exec, so that the
application does not inherit them.

The record is a JSON object with `version` (1), `key`, `policy`, `launch`,
`secret`, `root`, `helper` and `application`. A process is an object with `pid`
and `started`:

| Platform | `started` |
| --- | --- |
| macOS | Start time from `proc_pidinfo`: seconds, a dot, and microseconds padded to six digits |
| Linux | `/proc/sys/kernel/random/boot_id`, a colon, and field 22 of `/proc/<pid>/stat` |

After it confirms that the application ended, the helper removes the record if
its `helper` is the helper itself. In every other case it leaves the record.

### Messages

A message is a four-byte big-endian length followed by that many bytes of JSON.
The JSON is an object whose `type` names the message. Unknown types and fields
are invalid. The worker always speaks first, and waits for the replies below
before it sends its next message. Either end closes the connection after a
message it cannot accept.

The first worker's connection:

| Worker sends | Helper replies |
| --- | --- |
| `launch`: `versions`, `key`, `policy` | `accepted`: `version`, then, once the application runs, `launched`: `application` |
| `arm`: `launch`, `secret` | `armed`: `generation`, `window_ms` |

`launch` is 32 random hexadecimal digits and `secret` is 64. The worker sends
them only after the record is in place. All hexadecimal text is lowercase.

A successor's connection:

| Worker sends | Helper replies |
| --- | --- |
| `join`: `versions`, `key`, `policy`, `launch`, `nonce` | `challenge`: `version`, `generation`, `nonce`, `application`, `evidence`, `proof` |
| `prove`: `proof` | `joined`: `generation`, `window_ms` |

An armed or joined connection then accepts any number of:

| Worker sends | Helper replies |
| --- | --- |
| `check` | `running` |
| `handoff` | `retained`: `window_ms`, then closes |
| `stop`: `budget_ms` | `stopped`, then closes, or `unconfirmed` |

A helper can answer any message, or tell a controller it has lost control, with
`refused` and a `code`: `incompatible`, `invalid`, `key`, `policy`, `launch`,
`root`, `evidence`, `proof`, `busy`, `fenced` or `exited`. Treat a code you do
not know as a refusal.

`versions` lists every version the worker speaks. The helper picks one, or
refuses with `incompatible`. It reads `versions` before the other fields, which
a later version may change.

### Proofs

A proof is HMAC-SHA256, in lowercase hexadecimal. The key is the 64 characters
of `secret` as ASCII text, not the bytes they encode. The message is these
lines, each ending in a line feed:

```text
canonic-rejoin-v1
<helper in a challenge, controller in a prove>
<key>
<policy>
<launch>
<generation in decimal>
<nonce from join>
<nonce from challenge>
```

Each nonce is 32 random hexadecimal digits, new for every connection. Compare
proofs in constant time.

### Rules for a helper

- Accept only connections whose kernel-reported user is yours.
- Create every file before launching the application. A later join must not
  depend on being able to write.
- Before a challenge, and again before `joined`, check that the root and lock
  files are still the originals and that another process holds the root's lease.
- Disconnect the previous controller before sending `joined`.
- Start the full window when an armed controller disconnects or hands off. A
  failed join never extends it.
- After a failed launch, close the worker's connection before looking for a
  record to remove. The worker relies on that order to clean up after you.
- Send `stopped` only after the application has exited. Remove the record first.
  If that fails, still send `stopped`: the record then reads as stale, and a
  worker can retire it.

## Migrate from your own protocol

If your product already hands applications over with its own files and messages,
adopt this one launch at a time:

1. Give the new helper a new file name, and keep shipping the old helper's
   protocol code.
2. Use `Registration` for new launches only. Applications that an old helper
   holds stay under the old protocol until they end.
3. On startup, look for your old records first, then call `inspect`. Whichever
   exists decides which protocol to use. Launch only when neither does.
4. Never send these messages to an old helper, or your old ones to a new helper.
5. Before you allow downgrades, make sure the older release refuses to launch
   when it finds a `rejoin-<key>.json` file it does not understand.
6. Remove the old protocol once no old helper can still be running.
