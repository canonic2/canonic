//! Supabase route verification against an isolated fixture Docker socket.
use super::*;
use serde_json::{Value, json};
use std::{
    io::{BufRead, BufReader, Write},
    os::unix::net::UnixListener,
    time::Duration,
};

const ID: &str = "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";
const OTHER: &str = "bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb";
const NETWORK: &str = "cccccccccccccccccccccccccccccccccccccccccccccccccccccccccccccccc";
const DB: &str = "supabase_db_acme";
const BRIDGE: &str = "supabase_network_acme";
const PORT: u16 = 54322;

fn database() -> Value {
    json!({
        "Id": ID, "Name": format!("/{DB}"),
        "State": {"Running":true,"Paused":false,"Restarting":false},
        "Config":{"Image":"supabase/postgres:fixture","Labels":{"com.supabase.cli.project":"acme"}},
        "HostConfig":{"Privileged":false,"NetworkMode":BRIDGE},
        "NetworkSettings":{
            "Ports":{"5432/tcp":[{"HostIp":"127.0.0.1","HostPort":PORT.to_string()}]},
            "Networks":{(BRIDGE):{"NetworkID":NETWORK,"Aliases":["db"]}}
        },
        "Mounts":[{"Type":"volume","Name":DB}]
    })
}

#[test]
fn supabase_container_requires_the_reviewed_identity_and_both_routes() {
    let matches = |value| {
        serde_json::from_value::<Container>(value)
            .unwrap()
            .matches(ID, "acme", DB, BRIDGE, PORT)
    };
    assert!(matches(database()));
    for (pointer, replacement) in [
        ("/Id", json!(OTHER)),
        ("/Name", json!("/other")),
        ("/State/Paused", json!(true)),
        ("/Config/Labels/com.supabase.cli.project", json!("other")),
        ("/HostConfig/Privileged", json!(true)),
        ("/Mounts/0/Type", json!("bind")),
        (
            "/NetworkSettings/Ports/5432~1tcp/0/HostPort",
            json!("54321"),
        ),
        (
            "/NetworkSettings/Networks/supabase_network_acme/Aliases",
            json!(["other"]),
        ),
    ] {
        let mut value = database();
        *value.pointer_mut(pointer).unwrap() = replacement;
        assert!(!matches(value), "{pointer}");
    }
}

#[test]
fn supabase_inspection_refuses_a_second_member_with_the_database_alias() {
    for conflict in [false, true] {
        let temp = assert_fs::TempDir::new().unwrap();
        let socket = temp.path().join("docker.sock");
        let listener = UnixListener::bind(&socket).unwrap();
        let serve = std::thread::spawn(move || {
            let mut responses = vec![
                ("/info".into(), json!({"ID":"fixture","OSType":"linux"})),
                (format!("/containers/{ID}/json"), database()),
                (
                    format!("/networks/{NETWORK}"),
                    json!({
                        "Id":NETWORK,"Name":BRIDGE,"Driver":"bridge","Scope":"local",
                        "Containers":{(ID):{},(OTHER):{}}
                    }),
                ),
                (
                    format!("/containers/{OTHER}/json"),
                    json!({
                        "Id":OTHER,"Name":"/other",
                        "NetworkSettings":{"Networks":{(BRIDGE):{
                            "NetworkID":NETWORK,"DNSNames":[if conflict {"DB"} else {"other"}]
                        }}}
                    }),
                ),
            ];
            if !conflict {
                responses.push((format!("/volumes/{DB}"), json!({"Driver":"local"})));
            }
            for (route, response) in responses {
                let mut fds = [rustix::event::PollFd::new(
                    &listener,
                    rustix::event::PollFlags::IN,
                )];
                let timeout = Duration::from_secs(3).try_into().unwrap();
                assert_eq!(
                    rustix::event::poll(&mut fds, Some(&timeout)).unwrap(),
                    1,
                    "{route}"
                );
                let (mut stream, _) = listener.accept().unwrap();
                stream
                    .set_read_timeout(Some(Duration::from_secs(3)))
                    .unwrap();
                let mut request = BufReader::new(&mut stream);
                let mut line = String::new();
                request.read_line(&mut line).unwrap();
                assert_eq!(line, format!("GET {route} HTTP/1.0\r\n"));
                for line in request.lines() {
                    if line.unwrap().is_empty() {
                        break;
                    }
                }
                let response = response.to_string();
                write!(
                    stream,
                    "HTTP/1.0 200 OK\r\nContent-Length: {}\r\n\r\n{response}",
                    response.len()
                )
                .unwrap();
            }
        });
        assert_eq!(
            verify(
                &socket,
                ID,
                "acme",
                PORT,
                crate::docker::inspection_deadline()
            )
            .unwrap(),
            !conflict
        );
        serve.join().unwrap();
    }
}
