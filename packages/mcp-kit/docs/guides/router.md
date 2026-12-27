# Register tools with their handlers

Use `router::ToolRouter` when each tool has its own function. Combine
handwritten declarations and Rust models in a single catalog. For a server
that already implements `Handler`, delegate its `Request::Tool` branch to
`router.call(request, context)` and keep your existing admission policy.

## Derive the schemas

Enable `typed-tools`. Add `schemars` 1.2 and `serde` with its `derive` feature
to the package that declares the models. The [typed example](../../examples/typed.rs)
serves this operation over stdio.

```rust,ignore
use canonic_mcp_kit::{ServerInfo, router::{Route, ToolRouter}};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct Lookup {
    service: String,
}

#[derive(Serialize, JsonSchema)]
struct Status {
    running: bool,
}

let services = ["acme-api", "acme-mail"];
let status = Route::typed("status", "Check a service.", move |input: Lookup, context| {
    context.check().map_err(|_| "Request cancelled")?;
    Ok(Status { running: services.contains(&input.service.as_str()) })
});
let router = ToolRouter::new(ServerInfo::new("acme", "1"), [status])?;
```

Pass `router.catalog()` and the router as the handler to the same driver.
The driver passes the request context,
including cancellation and any verified HTTP grant, separately. The client
supplies only the input object. Use `deny_unknown_fields` to reject unknown
keys and check permissions before performing effects.

Input uses the deserialization names and output uses the serialization names.
Both schemas follow the existing [schema limits](schemas.md). Wrap scalar or
array inputs in a struct. For legacy callers, use an object output too.
Registration errors identify the tool and schema that failed preparation.

The driver validates input before dispatch. A successful return supplies
structured content and a JSON text block. The driver still validates the
result, including custom serializers. Return `Err(String)` for a message
safe to display to the caller. Keep internal diagnostics out of that string.

## Use a declared contract

`Route::new(tool, |call, context| ...)` uses an ordinary `Tool` and returns
a driver `Outcome`. Use it for custom content, input-required rounds or
asynchronous tasks. This form works with default features.

## Combine groups and adapt arguments

Give each module a namespace when its tool names overlap another module's.
For example, given two routes named `lookup`, each with a `key` argument,
the following publishes `billing.lookup` and `support.lookup`.

```rust,ignore
use canonic_mcp_kit::router::{Argument, namespace};
use serde_json::json;

let billing = billing_lookup.arguments([
    Argument::Rename("key", "invoice"),
    Argument::Bind("region", json!("west")),
    Argument::Hide("include_notes"),
])?;
let mut routes = namespace("billing", [billing])?;
routes.extend(namespace("support", [support_lookup])?);
let router = ToolRouter::new(ServerInfo::new("acme", "1"), routes)?;
let fingerprint = router.catalog().fingerprint("billing.lookup");
```

The router keeps group and declaration order and refuses duplicate final
names. Raw callbacks see the published name. Use the fingerprint to compare
the public definition, including descriptions, annotations and schemas.
It excludes the callback, bindings and approval settings. A fingerprint
doesn't establish that an operation is safe to run.

Argument edits accept top-level named properties on a simple object schema.
Declare each edit once. References and cross-field rules are refused.
Hide only optional fields and bind required fields to a valid value.
The public input is closed to extra keys. Root defaults and examples are
removed. The internal operation still receives the original names and the
server's constants after a second validation. For sensitive values and
caller-specific services, capture a dependency in the closure instead.

## Share a service across typed tools

Register a service once when several routes need the same connection pool,
cache or monitor. With the `Lookup` and `Status` types above, replace the
status route with the following.

```rust,ignore
use canonic_mcp_kit::router::Services;

struct Monitor(&'static [&'static str]);
let mut services = Services::default();
services.register(Monitor(&["acme-api", "acme-mail"]))?;
let status = services.typed(
    "status",
    "Check a service.",
    |input: Lookup, context, monitor: &Monitor| {
        context.check().map_err(|_| "Request cancelled")?;
        Ok(Status { running: monitor.0.contains(&input.service.as_str()) })
    },
)?;
let router = ToolRouter::new(ServerInfo::new("acme", "1"), [status])?;
```

The third parameter selects the registered Rust type. The service needs
`Send + Sync + 'static` and requires no schema or serialization. A missing
type returns `ServiceError::Missing` while building the route. Registering
the same type twice returns `ServiceError::Duplicate` and keeps the first
instance. Use separate newtypes for two instances or group dependencies
in a struct. Routes retain their instances when the registry goes away.

Only the input object appears in the argument schema. A client cannot
choose a service. Check the request context for caller-specific authority
on every call. For a single closure you can still capture state directly
with `Route::typed`.

## Support hosts that only call tools

Use `Route::prompt(tool_name, prompt, allow, render)` for one prompt. The
route derives a string argument schema and applies the prompt catalog's
required fields and input limits. The result preserves roles and content
in structured data and JSON text. Use `Route::resource(tool_name, resource,
allow, read)` for one fixed resource. It accepts no URI override and embeds
the returned contents. Apps documents keep their dedicated read path.

Both routes take an explicit `allow` callback. Check the original
`prompts/get` or `resources/read` operation and the request context using
the same policy as the native operation. A denied call skips the renderer
or reader. Also apply your [tool visibility policy](pagination.md#select-tools-for-a-caller)
to decide whether the tool itself may be discovered or called.
