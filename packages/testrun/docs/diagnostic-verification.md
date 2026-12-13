# Check what a diagnostic workflow is verified for

Diagnostic support depends on the host, target, runtime and build mode. Before
you rely on a result, check which combinations Testrun has been tested with:

```sh
testrun diagnostics capabilities --include-details
```

The `verification` field in the reply holds the inventory.

| Field | What it tells you |
| --- | --- |
| `selectedLiveAcceptance` | Combinations tested with a real app and runtime. `host` and `toolchain` give the exact versions, `coverage` lists what worked and `limits` what wasn't tested. |
| `cells` | Every platform and runtime family. `liveAcceptance` shows how far it has been tested, and `gaps` lists what is still unverified. |
| `scopeRequired` | What to decide before collecting from your own app. |

A `liveAcceptance` value of `unverified` or `host_fixture_only` means Testrun
can read that family's data, but capturing it from a live app hasn't been
tested. A tested combination doesn't cover other versions, physical devices or
release builds unless its entry says so.

## Use a combination that isn't listed

You can still collect from it. Treat the first result as a trial:

1. Choose the exact target, app build and runtime, the tools and symbols you
   need, and a time and storage limit. A platform name alone isn't enough.
2. Use a disposable app or test device. Select production accounts and
   physical devices only when you mean to.
3. Start with a short capture and compare it with something you already know,
   such as an error you triggered yourself.
4. Check the result for unavailable fields, lost events and partial coverage
   before drawing a conclusion.

[Capture access and cost](diagnostic-access.md) covers permissions, limits and
what each operation costs. [Diagnostic formats](diagnostic-formats.md) lists the
files Testrun can import instead of capturing live.
