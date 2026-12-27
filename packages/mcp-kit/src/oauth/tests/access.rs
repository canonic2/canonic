use super::{
    assertions::{ec_jwk, es256, key_set, merged},
    *,
};

#[test]
fn access_tokens_are_bound_to_issuer_key_type_audience_and_lifetime() {
    let resource =
        ResourceServer::new(ResourceOptions::new(RESOURCE, vec![ISSUER.into()])).unwrap();
    let keys = key_set(&[ec_jwk("partner-1")]);
    let verifier = JwtVerifier::new(&resource, ISSUER, SigningAlgorithm::Es256, &keys).unwrap();
    assert!(
        JwtVerifier::new(
            &resource,
            "https://other.example",
            SigningAlgorithm::Es256,
            &keys
        )
        .is_err()
    );
    assert!(JwtVerifier::new(&resource, ISSUER, SigningAlgorithm::Rs256, &keys).is_err());
    let now = SystemTime::now()
        .duration_since(SystemTime::UNIX_EPOCH)
        .unwrap()
        .as_secs();
    let claims = json!({
        "iss":ISSUER,"aud":[RESOURCE],"iat":now,"exp":now+3600,"sub":"user",
        "client_id":"desktop","jti":"token-1","scope":"read list"
    });
    let verify = |token: &str| {
        let value = format!("Bearer {token}");
        let head = RequestHead {
            method: "POST",
            target: "/mcp",
            headers: &[("Authorization", value.as_bytes())],
        };
        let bearer = resource.bearer(&head).unwrap();
        assert!(
            verifier
                .verify(bearer, "https://other.example/mcp")
                .is_err()
        );
        verifier.verify(bearer, RESOURCE)
    };
    let header = json!({"typ":"at+jwt"});
    let grant = verify(&es256(&header, &claims)).expect("valid access token");
    assert_eq!(grant.subject(), Some("user"));
    assert_eq!(grant.client_id(), Some("desktop"));
    assert!(grant.has_scope("list"));
    for change in [
        json!({"iss":"https://other.example"}),
        json!({"aud":"https://other.example/mcp"}),
        json!({"exp":now}),
        json!({"nbf":now+3600}),
        json!({"iat":now+3600}),
        json!({"jti":null}),
        json!({"scope":["list"]}),
        json!({"cnf":{"jkt":"key"}}),
    ] {
        assert!(verify(&es256(&header, &merged(claims.clone(), &change))).is_err());
    }
    for change in [
        json!({"typ":"JWT"}),
        json!({"kid":"unknown"}),
        json!({"crit":["other"]}),
        json!({"alg":"RS256"}),
    ] {
        assert!(verify(&es256(&merged(header.clone(), &change), &claims)).is_err());
    }
    let token = es256(&header, &claims);
    let other = es256(&header, &merged(claims, &json!({"sub":"different"})));
    let signed = token.rsplit_once('.').unwrap().0;
    let wrong_signature = other.rsplit_once('.').unwrap().1;
    assert!(verify(&format!("{signed}.{wrong_signature}")).is_err());
}

#[test]
fn client_snapshots_resolve_only_the_pinned_document_and_key_pair() {
    let id = "https://desktop.example/client.json";
    let key_uri = "https://desktop.example/keys.json";
    let body = serde_json::to_vec(&json!({
        "client_id":id,"client_name":"Acme","redirect_uris":[REDIRECT],
        "token_endpoint_auth_method":"private_key_jwt","jwks_uri":key_uri
    }))
    .unwrap();
    let keys = key_set(&[ec_jwk("desktop")]);
    let mut clients = ClientDocuments::default();
    assert!(clients.insert(id, &body, None).is_err());
    assert!(
        clients
            .insert("https://other.example/client.json", &body, Some(&keys))
            .is_err()
    );
    assert!(clients.insert(id, &body, Some(b"{}")).is_err());
    clients.insert(id, &body, Some(&keys)).unwrap();
    assert!(clients.insert(id, &body, Some(&keys)).is_err());
    assert_eq!(clients.resolve(id).unwrap(), body);
    assert_eq!(clients.resolve_jwks(id, key_uri).unwrap(), keys);
    assert!(
        clients
            .resolve("https://other.example/client.json")
            .is_err()
    );
    assert!(
        clients
            .resolve_jwks(id, "https://other.example/keys.json")
            .is_err()
    );
    assert!(
        clients
            .resolve_jwks("https://other.example/client.json", key_uri)
            .is_err()
    );
}
