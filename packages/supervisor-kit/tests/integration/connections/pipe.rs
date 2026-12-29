//! The named pipe beside a manager's socket, through ordinary file handles.

use super::*;
use canonic_supervisor_kit::{
    frame,
    pipe::{self, Pipe},
    protocol::Reply,
};
use std::{
    fs::{File, OpenOptions},
    time::Instant,
};

/// A pipe name of each test's own: pipe names are global, and tests of one
/// process run at the same time.
fn manager_id(test: &str) -> String {
    format!("{}-{test}", identity().manager_id)
}

/// A client of the pipe of `id`, once it exists and has a free instance.
fn open(id: &str) -> File {
    let address = pipe::address(id).unwrap();
    wait(|| {
        OpenOptions::new()
            .read(true)
            .write(true)
            .open(&address)
            .ok()
    })
}

/// The connection handoff, as a client outside this library performs it.
fn handshake(client: &mut File, payload: Value) -> Reply {
    let open = json!({ "connection": request(payload) });
    frame::write_json(client, &open, frame::DEFAULT_LIMIT).unwrap();
    let admitted: Reply = frame::read_json(client, frame::DEFAULT_LIMIT).unwrap();
    assert_eq!(admitted.accepted, Some(true));
    frame::read_json(client, frame::DEFAULT_LIMIT).unwrap()
}

fn handed_over(handler: &Sessions) -> Connection {
    wait(|| handler.state.lock().unwrap().1.pop())
}

#[test]
fn a_pipe_client_is_handed_over_and_reads_what_was_written_before_the_close() {
    let (_temp, root) = root();
    let gate = Admission::new();
    let handler = Arc::new(Sessions::default());
    let id = manager_id("handover");
    let pipe = Pipe::open(&root, &id, 4).unwrap();
    assert!(Pipe::open(&root, &id, 4).is_err());
    let server = start(&root, &gate, &handler, 1);
    ready(&root);

    let mut client = open(&id);
    assert_eq!(handshake(&mut client, Value::Null).data, "connected");
    let (mut stream, guard) = handed_over(&handler).into_parts();
    // The manager writes first, while the pipe waits for the silent client.
    stream.write_all(b"server-first").unwrap();
    let mut bytes = [0; 12];
    client.read_exact(&mut bytes).unwrap();
    assert_eq!(&bytes, b"server-first");
    client.write_all(b"client-reply").unwrap();
    stream.read_exact(&mut bytes).unwrap();
    assert_eq!(&bytes, b"client-reply");

    // More than one instance buffers, written and closed before it is read.
    let last = vec![7; 1024 * 1024];
    std::thread::scope(|scope| {
        scope.spawn(move || {
            stream.write_all(&last).unwrap();
            drop(stream);
            drop(guard);
        });
        let mut received = Vec::new();
        // Windows reports the closed pipe as an error after its last bytes.
        let _ = client.read_to_end(&mut received);
        assert_eq!(received.len(), 1024 * 1024);
        assert!(received.iter().all(|byte| *byte == 7));
    });

    // A client that leaves is seen as EOF, and its slot is free again.
    let mut client = open(&id);
    handshake(&mut client, Value::Null);
    let connection = handed_over(&handler);
    drop(client);
    assert_eq!(connection.stream().read(&mut [0]).unwrap_or(0), 0);
    drop(connection);

    stop(&root, "drain");
    server.join().unwrap().unwrap();
    drop(pipe);
    let address = pipe::address(&id).unwrap();
    assert!(OpenOptions::new().read(true).open(address).is_err());
}

#[test]
fn a_full_pipe_disconnects_clients_and_dropping_it_ends_the_open_ones() {
    let (_temp, root) = root();
    let gate = Admission::new();
    let handler = Arc::new(Sessions::default());
    let id = manager_id("full");
    let pipe = Pipe::open(&root, &id, 1).unwrap();
    let server = start(&root, &gate, &handler, 2);
    ready(&root);

    let mut client = open(&id);
    handshake(&mut client, Value::Null);
    let connection = handed_over(&handler);
    let mut refused = open(&id);
    assert_eq!(refused.read(&mut [0]).unwrap_or(0), 0);

    // The manager still holds the connection, so nothing closes it but the pipe.
    let ended = std::thread::spawn(move || {
        let mut connection = connection.stream();
        connection.read(&mut [0]).unwrap_or(0)
    });
    drop(pipe);
    assert_eq!(client.read(&mut [0]).unwrap_or(0), 0);
    assert_eq!(ended.join().unwrap(), 0);

    stop(&root, "drain");
    server.join().unwrap().unwrap();
}

#[test]
fn dropping_the_pipe_ends_a_connection_whose_manager_reads_nothing() {
    let (_temp, root) = root();
    let gate = Admission::new();
    let handler = Arc::new(Sessions::default());
    let id = manager_id("stalled");
    let pipe = Pipe::open(&root, &id, 1).unwrap();
    let server = start(&root, &gate, &handler, 1);
    ready(&root);

    let mut client = open(&id);
    handshake(&mut client, Value::Null);
    // Held and never read, so the client's bytes fill the socket and the
    // copy waits to write more.
    let connection = handed_over(&handler);
    let writer = std::thread::spawn(move || {
        let chunk = vec![1; 1024 * 1024];
        while client.write_all(&chunk).is_ok() {}
    });
    std::thread::sleep(Duration::from_millis(500));
    let dropped = Instant::now();
    drop(pipe);
    assert!(
        dropped.elapsed() < Duration::from_secs(5),
        "{:?}",
        dropped.elapsed()
    );
    writer.join().unwrap();
    // What the client wrote is still buffered; then the connection ends.
    std::io::copy(&mut connection.stream(), &mut std::io::sink()).unwrap();
    drop(connection);

    stop(&root, "drain");
    server.join().unwrap().unwrap();
}
