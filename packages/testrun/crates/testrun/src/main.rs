//! Own the executable's Tokio runtime and return the library's CLI status.
use std::process::ExitCode;
fn main() -> ExitCode {
    if let Some(status) = testrun::diagnostic_parser_entry() {
        return status;
    }
    if let Some(status) = testrun::guard_exec_entry() {
        return status;
    }
    if let Err(error) = testrun::drivers::configure_drivers() {
        eprintln!("{error}");
        return ExitCode::FAILURE;
    }
    let input = match testrun::cli::parse() {
        Ok(input) => input,
        Err(status) => return status,
    };
    let stdio = input.is_mcp_server();
    // Browser work, which goals run on worker threads, outgrows the default
    // 2 MiB stack in unoptimized builds. Only the pages it uses take memory.
    let runtime = tokio::runtime::Builder::new_multi_thread()
        .thread_stack_size(16 * 1024 * 1024)
        .enable_all()
        .build()
        .expect("Testrun runtime starts");
    let result = runtime.block_on(testrun::cli::run_to_exit(input));
    // Only the MCP client's stdin has a non-cancellable blocking read. Device
    // actors and other commands retain their normal runtime shutdown semantics.
    if stdio {
        runtime.shutdown_background();
    }
    result
}
