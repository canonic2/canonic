#![cfg(all(feature = "opencode", feature = "relay"))]
use canonic_agent_kit::opencode::api::Api;
use serde_json::json;

#[test]
fn request_and_explicit_response_validation_resolve_only_reachable_local_definitions() {
    let schema = json!({
        "paths":{"/api/example":{"post":{"operationId":"example",
            "requestBody":{"content":{"application/json":{"schema":{"$ref":"#/components/schemas/Record"}}}},
            "responses":{"200":{"content":{"application/json":{"schema":{
                "type":"object","properties":{"data":{"type":"array","items":{"$ref":"#/components/schemas/Record"}}},
                "required":["data"]
            }}}},"204":{"description":"Empty"}}}}},
        "components":{"schemas":{
            "Record":{"type":"object","properties":{"id":{"$ref":"#/components/schemas/Event.ID"},
                "value":{"type":"string","examples":[{"$ref":"literal"}]}},"required":["id"],"additionalProperties":false},
            "Event.ID":{"type":"string","pattern":"^evt_"},
            "Unsafe":{"$ref":"https://example.com/remote"},
            "Missing":{"$ref":"#/components/schemas/other"},
            "Cycle":{"$ref":"#/components/schemas/Cycle"}
        }}
    });
    let original = schema.clone();
    let api = Api::discover(&schema).unwrap();
    let request = api.input("example").unwrap();
    let record = json!({"id":"evt_a"});
    request.check(&record).unwrap();
    assert!(request.check(&json!({"id":"a"})).is_err());
    assert!(
        request
            .check(&json!({"id":"evt_a","private":"value"}))
            .is_err()
    );
    let result = api.output("example", 200).unwrap();
    result.check(&json!({"data":[record]})).unwrap();
    assert!(result.check(&json!({"data":[{}]})).is_err());
    assert!(api.output("example", 204).is_err());
    assert!(api.output("example", 418).is_err());
    api.component("Event.ID")
        .unwrap()
        .check(&json!("evt_x"))
        .unwrap();
    for name in ["Missing", "Unsafe", "Cycle", "Other", "../Record"] {
        assert!(api.component(name).is_err());
    }
    assert_eq!(schema, original);
}

#[test]
fn linked_configuration_preserves_gateway_path_constraints() {
    let schema = json!({
        "paths":{"/api/config":{"get":{"operationId":"config.get",
            "responses":{"200":{"content":{"application/json":{"schema":{
                "type":"array","items":{"$ref":"#/components/schemas/Config.ProviderEncoded"}
            }}}}}
        }}},
        "components":{"schemas":{"Config.ProviderEncoded":{"type":"object","properties":{
            "discovery":{"type":"object","properties":{
                "path":{"type":"string","pattern":r"^\/(?![/\\])[^\\\s]*$"}
            }}
        }}}}
    });
    let api = Api::discover(&schema).expect("catalog");
    let output = api.output("config.get", 200).expect("provider schema");
    let check = |path: &str| output.check(&json!([{"discovery":{"path":path}}]));
    for path in ["/", "/v1/models", "/v1//list"] {
        assert!(check(path).is_ok());
    }
    for path in ["", "//other", "/bad path", "/foo\\bar", "models"] {
        assert!(check(path).is_err());
    }
}

#[test]
fn exchange_admits_only_the_exact_route_parameters_body_and_declared_success() {
    use canonic_agent_kit::opencode::api::Response;
    let schema = json!({"paths":{"/api/query/{id}":{"post":{
        "operationId":"find",
        "parameters":[
            {"in":"path","name":"id","required":true,"schema":{"type":"string","pattern":"^item_"}},
            {"in":"query","name":"type","schema":{"anyOf":[{"type":"string"},{"type":"array","items":{"type":"string"}}]}},
            {"in":"query","name":"limit","schema":{"type":"string"}},
            {"in":"query","name":"location","style":"deepObject","schema":{"type":"object","properties":{"directory":{"type":"string"}}}}
        ],
        "requestBody":{"required":true,"content":{"application/json":{"schema":{"type":"string"}}}},
        "responses":{"200":{"content":{"application/json":{"schema":{"type":"integer"}}}},
                     "204":{"description":"No result"}}
    }},"/api/other":{"post":{"operationId":"other"}}}});
    let api = Api::discover(&schema).unwrap();
    let checked = api.contract("find").unwrap();
    let request = || {
        api.prepare(
            "find",
            &[("id", "item_one")],
            vec![
                ("location[directory]".into(), "/work".into()),
                ("type".into(), "image".into()),
                ("type".into(), "video".into()),
                ("limit".into(), "10".into()),
            ],
            Some(json!("private")),
        )
        .unwrap()
    };
    let result = checked
        .exchange(request(), |r| {
            assert_eq!(r.query.len(), 4);
            Ok(Response {
                status: 200,
                body: Some(json!(4)),
            })
        })
        .unwrap();
    assert_eq!(result.body, Some(json!(4)));
    for pair in [
        ("limit", "20"),
        ("location[directory]", "/other"),
        ("location", "/other"),
        ("other", "value"),
    ] {
        let mut invalid = request();
        invalid.query.push((pair.0.into(), pair.1.into()));
        assert!(checked.exchange(invalid, |_| panic!()).is_err());
    }
    let mut invalid = request();
    for path in ["/api/query/other", "/api/other"] {
        path.clone_into(&mut invalid.path);
        assert!(checked.request(&invalid).is_err());
    }
    invalid = request();
    for body in [None, Some(json!(false))] {
        invalid.body = body;
        assert!(checked.request(&invalid).is_err());
    }
    checked
        .response(&Response {
            status: 204,
            body: None,
        })
        .unwrap();
    for (status, body) in [
        (204, Some(serde_json::Value::Null)),
        (200, None),
        (200, Some(json!("bad"))),
        (201, Some(json!(4))),
    ] {
        assert!(checked.response(&Response { status, body }).is_err());
    }
}
