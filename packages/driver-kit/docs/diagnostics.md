# Read logs and inspect processes on macOS

`desktop::diagnostics` reads the macOS log and crash reports, and inspects
running processes. It works with any process macOS lets you inspect, whether or
not Driver Kit started it. To use it, enable the `diagnostics` feature of
`canonic-driver-kit`.

Windows and Linux return `CAPABILITY_UNAVAILABLE`, except for `reports::list`,
which can read a folder of reports copied from a Mac.

Call the functions on a Tokio runtime with I/O and time enabled. Every
`timeout` covers the whole call.

| To get | Use | Needs |
| --- | --- | --- |
| New log messages as they arrive | `logs::Query::stream` | |
| Messages already stored, or a `.logarchive` | `logs::Query::history` | An administrator account for this Mac's own store |
| Crash, hang and resource reports | `reports::folders`, `reports::list` | |
| CPU, memory in RAM and state | `process::usage` | |
| Open files, sockets and pipes | `process::open_files` | |
| What a process is busy with or stuck on | `process::sample` | |
| The memory total Activity Monitor shows | `memory::footprint` | |
| Leaked memory | `memory::leaks` | |
| Heap objects, regions, repeated strings and allocations | `memory::inspect` | `MallocStackLogging=1` in the process for allocations |
| A copy of memory to study later | `memory::save_graph` | |
| The result of `lldb` commands | `debugger::debug` | Xcode or its Command Line Tools |
| An Instruments trace, and its tables as XML | `trace::Recording`, `trace::contents`, `trace::export` | Xcode |

## Follow an app's log

```rust
use canonic_driver_kit::{desktop::diagnostics::logs::{Level, Query}, error::Result};

async fn first_failure() -> Result<Option<String>> {
    let query = Query {
        process: Some("Acme".into()),
        predicate: Some("subsystem == \"com.example.acme\"".into()),
        level: Level::Debug,
        options: Vec::new(),
    };
    let mut logs = query.stream()?;
    while let Some(entry) = logs.next().await? {
        if matches!(entry.level.as_deref(), Some("Error" | "Fault")) {
            return Ok(entry.message);
        }
    }
    Ok(None)
}
```

`predicate` is an `NSPredicate`; run `log help predicates` for its fields.
Dropping `Logs` stops the stream. Start the stream before the action you want to
observe, and wait for a first message when you need to know it is running.
Values an app logs as private appear as `<private>`. macOS also applies the
options and filters in your `~/.logrc`, so check that file if messages are
missing.

To search the past, pass a `History` to `history`. `next` returns `None` at the
end. Always give a `range`, a process or a filter: the store can hold days of
messages.

## Find a crash

`reports::list` returns a folder's reports, newest first. Check the folders from
`reports::folders` again after a crash, because macOS can take several seconds to
write one. Match `process` and compare `modified` with the time you started the
app. In a report's `header()`, `bug_type` is `309` for a crash. The rest of an
`.ips` crash report is a second JSON document after the first line.

## Inspect a process

Logs and usage cover every process. For stacks, memory and debugging, macOS lets
you inspect processes of your own user that allow it, which includes apps you
build for debugging. It refuses many of its own programs and most apps
distributed to customers. The error's `diagnostic` has the tool's explanation.

Sampling and memory inspection pause the process, for a moment or for several
seconds when it is large. Attaching the debugger keeps it paused until the
commands end. macOS asks for a password the first time, unless Developer Mode is
enabled with `sudo DevToolsSecurity -enable`.

`debugger::debug` runs any `lldb` command, and those can change the process, run
programs and run Python code. If it reaches its timeout while attached, the
process can end too.

## Record a trace

```rust
use canonic_driver_kit::{desktop::diagnostics::trace::{Recording, Target}, error::Result};
use std::{num::NonZeroU32, path::Path, time::Duration};

async fn profile(pid: NonZeroU32, file: &Path) -> Result<()> {
    Recording {
        template: "Time Profiler".into(),
        instruments: Vec::new(),
        target: Target::Process(pid),
        device: None,
        duration: Duration::from_secs(5),
        options: Vec::new(),
    }
    .save(file, Duration::from_secs(120))
    .await
}
```

`trace::templates` and `trace::instruments` list the names you can use. Give
`save` much more time than `duration`, because Instruments processes the
recording before it saves it. A recording can't be ended early.

With `Target::Launch`, the program ends with the recording. Other processes on
the Mac can read the `environment` you give it. After a timeout, check that the
program has ended.

## Handle the results as private

Logs, memory reports and open files can contain personal data. So can the
`diagnostic` in an error, which quotes the tool's output. A trace also
stores the environment variables of the program it recorded, which often include
access tokens. Pass `-noContent` to `memory::leaks` to leave out the contents of
memory. Review a file before you share it.
