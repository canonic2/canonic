//! Foreground connector for the seeded Hub Proxy relay.

#[cfg(unix)]
fn main() -> std::process::ExitCode {
    canonic_hub::integrations::proxy_connector::main()
}

#[cfg(not(unix))]
fn main() -> std::process::ExitCode {
    eprintln!("hub-proxy-connector requires Hub's Unix runtime");
    std::process::ExitCode::FAILURE
}
