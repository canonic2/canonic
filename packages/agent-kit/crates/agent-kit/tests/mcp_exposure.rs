//! Applications own their tools and handlers in both discovery modes.
#![cfg(feature = "relay")]
#[path = "mcp_exposure/endpoint.rs"]
mod endpoint;
use canonic_agent_kit::dispatch::t3::remote::access::{Denial, Guard, Invocation};
use canonic_agent_kit::{
    dispatch::t3::remote::Remote,
    mcp::{
        Catalog, Client, Connection, Protocol,
        exposure::{CALL, Mode, SEARCH},
    },
};
use endpoint::{Endpoint, LIST, SET};
use serde_json::{Value, json};
use std::cell::RefCell;

fn simple() -> Value {
    json!({"title":"Summary"})
}

fn connect(profile: Protocol, mode: Mode) -> Connection<Endpoint> {
    Connection::open(
        Endpoint::open(mode),
        profile,
        &json!({"name":"client","version":"1"}),
        &json!({}),
    )
    .expect("MCP")
}

#[test]
fn a_dynamic_search_reloads_the_callers_catalog_on_both_profiles() {
    for profile in [Protocol::Initialize, Protocol::Discover] {
        let mut remote = Client::new(connect(profile, Mode::Dynamic));
        remote.refresh(Catalog::Tools).unwrap();
        assert_eq!(
            remote
                .catalog(Catalog::Tools)
                .unwrap()
                .keys()
                .map(String::as_str)
                .collect::<Vec<_>>(),
            [SEARCH]
        );
        let result = remote.search_tools(SET).unwrap();
        let row = &result["structuredContent"]["tools"][0];
        assert_eq!(row["name"], SET);
        assert!(row.get("inputSchema").is_none());
        assert!(remote.catalog(Catalog::Tools).unwrap().contains_key(SET));
        assert!(!remote.catalog(Catalog::Tools).unwrap().contains_key(LIST));
        let saved = remote.call(SET, simple()).unwrap();
        remote.search_tools(LIST).unwrap();
        assert!(remote.catalog(Catalog::Tools).unwrap().contains_key(SET));
        let listed = remote.call(LIST, json!({})).unwrap();
        assert_eq!(
            listed["structuredContent"]["current"],
            saved["structuredContent"]["saved"]
        );
    }
}

#[test]
fn a_plain_client_can_review_the_target_and_envelope_without_a_t3_session() {
    for profile in [Protocol::Initialize, Protocol::Discover] {
        let mut client = Client::new(connect(profile, Mode::Proxy));
        client.refresh(Catalog::Tools).unwrap();
        let result = client.search_tools("record").unwrap();
        assert!(
            result["structuredContent"]["tools"]
                .as_array()
                .unwrap()
                .iter()
                .any(|t| t["name"] == SET)
        );
        let mut seen = Vec::new();
        for denied in [SET, CALL] {
            assert!(
                client
                    .call_proxy(SET, simple(), |name, _| {
                        seen.push(name.to_owned());
                        name != denied
                    })
                    .is_err()
            );
        }
        assert_eq!(seen, [SET, SET, CALL]);
        for name in [" record_set", SEARCH, CALL] {
            assert!(
                client
                    .call_proxy(name, simple(), |_, _| panic!("invalid target"))
                    .is_err()
            );
        }
        let before = client.call_proxy(LIST, json!({}), |_, _| true).unwrap();
        assert!(before["structuredContent"]["current"].is_null());
        let result = client
            .call_proxy(SET, simple(), |name, input| match name {
                SET => input == &simple(),
                CALL => input["name"] == SET && input["arguments"] == simple(),
                _ => false,
            })
            .unwrap();
        assert_eq!(result["structuredContent"]["saved"], "Summary");
        assert_eq!(client.catalog(Catalog::Tools).unwrap().len(), 2);
    }
}

#[test]
fn a_fixed_listing_preserves_the_real_operations_and_their_access_checks() {
    for profile in [Protocol::Initialize, Protocol::Discover] {
        let seen = RefCell::new(Vec::new());
        let guard = Guard::new(connect(profile, Mode::Proxy), |request| {
            if let Invocation::Call { name, arguments } = request {
                seen.borrow_mut().push(name.to_owned());
                if name == SET && arguments["title"] != "Summary" {
                    return Err(Denial::Unavailable);
                }
            }
            Ok(())
        });
        let mut remote = Remote::connect(guard).unwrap();
        let result = remote.call(SEARCH, json!({"query":"record"})).unwrap();
        assert!(
            result["structuredContent"]["tools"]
                .as_array()
                .unwrap()
                .iter()
                .any(|t| t["name"] == LIST && t["inputSchema"]["type"] == "object")
        );
        assert_eq!(remote.tools().len(), 2);
        assert!(
            remote
                .call(CALL, json!({"name":SET,"arguments":{"title":"other"}}))
                .is_err()
        );
        assert!(
            remote
                .call(CALL, json!({"name":" t3_thread_launch "}))
                .is_err()
        );
        assert!(
            remote
                .call(CALL, json!({"name":"\u{feff}t3_thread_launch"}))
                .is_err()
        );
        remote.set_linked_access(false);
        assert!(
            remote
                .call(
                    CALL,
                    json!({"name":LIST,"arguments":{"environmentId":"other"}})
                )
                .is_err()
        );
        let reply = remote
            .call(CALL, json!({"name":SET,"arguments":simple()}))
            .unwrap();
        let id = &reply["structuredContent"]["saved"];
        assert!(id.is_string());
        let list = remote.call(CALL, json!({"name":LIST})).unwrap();
        assert_eq!(list["structuredContent"]["current"], *id);
        assert_eq!(seen.into_inner(), [SEARCH, SET, SET, CALL, LIST, CALL]);
    }
}
