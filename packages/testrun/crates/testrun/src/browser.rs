//! Testrun's browser tools and dispatch over the native runtime.
pub use canonic_driver_kit_browser::browser::*;

pub mod api;
mod catalog;
mod inspection;
pub(crate) use inspection::inspect;
pub mod surface;
pub mod transfer {
    pub use canonic_driver_kit_browser::browser::transfer::*;
    use serde_json::Value;

    pub fn argument_byte_limit(tool: &str) -> usize {
        match tool {
            "browser_send" | "act" => FIXTURE_FRAME_BYTES,
            _ => canonic_mcp_kit::schema::MAX_VALUE_BYTES,
        }
    }

    pub fn fixture_path_guidance(tool: &str, args: &Value) -> crate::error::Result<()> {
        let (request, batch, discriminator) = match tool {
            "browser_send" => (
                args.get("request"),
                &args["request"]["requests"],
                "operation",
            ),
            "act" => (None, &args["actions"], "action"),
            _ => return Ok(()),
        };
        let batch = batch.as_array().into_iter().flatten().take(8);
        let supplied = request.into_iter().chain(batch).any(|request| {
            request[discriminator] == "fixture_register" && request["fixture"].get("path").is_some()
        });
        if supplied {
            return Err(crate::error::Error::invalid(
                "fixture_register accepts fixture.dataBase64. To register a local file, use testrun browser fixture-register PATH",
            ));
        }
        Ok(())
    }
}
