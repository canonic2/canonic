//! Acme counter API: answers with its workspace and a visit count kept in XDG data.

use std::{
    env, fs,
    io::{Read, Write},
    net::TcpListener,
    path::PathBuf,
};

fn main() {
    let port: u16 = env::var("API_PORT").expect("API_PORT").parse().expect("port");
    let data = PathBuf::from(env::var("XDG_DATA_HOME").expect("XDG_DATA_HOME"));
    let workspace = env::var("HUB_WORKSPACE_ID").unwrap_or_default();
    let listener = TcpListener::bind(("127.0.0.1", port)).expect("bind the assigned port");
    for stream in listener.incoming() {
        let Ok(mut stream) = stream else { continue };
        let mut request = [0; 4096];
        let read = stream.read(&mut request).unwrap_or(0);
        let line = String::from_utf8_lossy(&request[..read]);
        let body = if line.starts_with("GET /visit ") {
            let file = data.join("api-visits");
            let count = fs::read_to_string(&file)
                .ok()
                .and_then(|text| text.trim().parse::<u64>().ok())
                .unwrap_or(0)
                + 1;
            let _ = fs::write(&file, count.to_string());
            format!("rust {workspace} {count}")
        } else {
            "ok".to_owned()
        };
        let _ = write!(
            stream,
            "HTTP/1.1 200 OK\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{body}",
            body.len()
        );
    }
}
