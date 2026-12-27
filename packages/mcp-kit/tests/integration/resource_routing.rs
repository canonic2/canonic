use canonic_mcp_kit::{
    Resource, ResourceTemplate,
    resource::{ResourceRouter, RouteError},
};

#[test]
fn exact_then_most_specific_template_then_ties_are_refused() -> Result<(), RouteError> {
    let router = ResourceRouter::new(
        vec![(
            Resource::new("acme://items/staff/latest", "latest"),
            "exact",
        )],
        vec![
            (
                ResourceTemplate::new("acme://items/{group}/{id}", "any"),
                "any",
            ),
            (
                ResourceTemplate::new("acme://items/staff/{id}", "staff"),
                "staff",
            ),
            (
                ResourceTemplate::new("acme://items/{group}/daily", "daily"),
                "daily",
            ),
        ],
    )?;
    let exact = router.resolve("acme://items/staff/latest")?.expect("fixed");
    assert_eq!(*exact.handler, "exact");
    assert_eq!(exact.variables, std::collections::BTreeMap::new());
    let staff = router
        .resolve("acme://items/staff/caf%C3%A9")?
        .expect("staff");
    assert_eq!(*staff.handler, "staff");
    assert_eq!(staff.variables["id"], "café");
    let other = router
        .resolve("acme://items/public/a%252Fb")?
        .expect("other");
    assert_eq!(other.variables["group"], "public");
    assert_eq!(other.variables["id"], "a%2Fb");
    assert!(matches!(
        router.resolve("acme://items/staff/daily"),
        Err(RouteError::Ambiguous)
    ));
    assert!(router.resolve("acme://items/staff/a?q=1")?.is_none());
    assert!(router.resolve("acme://other/staff/a")?.is_none());
    Ok(())
}

#[test]
fn malformed_or_noninvertible_templates_and_unsafe_captures_fail() -> Result<(), RouteError> {
    for path in ["{id}/{id}", "{+path}", "id-{id}", "{id:2}", "{x,y}"] {
        let template = ResourceTemplate::new(format!("acme://items/{path}"), "unsafe");
        assert!(ResourceRouter::new(vec![], vec![(template, ())]).is_err());
    }
    let template = ResourceTemplate::new("acme://items/{id}", "item");
    let router = ResourceRouter::new(vec![], vec![(template, ())])?;
    for id in [
        "%ff", "%00", "%2f", "a%5Cb", "%", "%2", "%GG", "..", "%2e%2E",
    ] {
        assert!(
            router.resolve(&format!("acme://items/{id}")).is_err(),
            "{id}"
        );
    }
    Ok(())
}
