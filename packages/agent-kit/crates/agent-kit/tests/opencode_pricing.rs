//! Tiered gateway rates with host-selected input limits.
#![cfg(feature = "opencode")]
use canonic_agent_kit::opencode::{
    definitions::Invalid,
    models::pricing::{InputPrice, MissingCache, Prices, Usage, Window, opencode_limits},
};
use serde_json::json;

#[test]
fn model_picker_separates_unpriced_input_from_free_and_paid_tiers() -> Result<(), Invalid> {
    assert_eq!(InputPrice::classify(&json!([]))?, InputPrice::Unpriced);
    assert!(Prices::parse(&json!([]), MissingCache::Input).is_err());
    let base = json!({"input":0,"output":3});
    assert_eq!(InputPrice::classify(&base)?, InputPrice::Free);
    let tier = json!({"tier":{"type":"context","size":500},"input":1,"output":3});
    assert_eq!(
        InputPrice::classify(&json!([tier, base]))?,
        InputPrice::Paid
    );
    assert!(InputPrice::classify(&json!([{"output":2}])).is_err());
    assert!(InputPrice::classify(&json!([{"input":-1,"output":0}])).is_err());
    Ok(())
}

#[test]
fn a_cache_read_can_move_the_request_across_a_price_threshold() -> Result<(), Invalid> {
    let rates = Prices::parse(
        &json!([
            {"tier":{"type":"context","size":1000},"input":4,"output":8,"cache":{"read":1,"write":6}},
            {"input":2,"output":4,"cache":{"read":0.5,"write":3}}
        ]),
        MissingCache::Unknown,
    )?;
    let mut usage = Usage::parse(
        &json!({"input":900,"output":90,"reasoning":10,"cache":{"read":80,"write":20}}),
    )?;
    assert_eq!(usage.context(), 1000);
    assert!((rates.estimate(usage)? - 0.0023).abs() < 1e-12);
    usage.read += 1;
    assert!((rates.estimate(usage)? - 0.004_601).abs() < 1e-12);
    assert_eq!(rates.first_increase(), Some(1000));
    Ok(())
}

#[test]
fn a_missing_cache_price_is_distinct_from_an_explicit_zero() -> Result<(), Invalid> {
    let price = json!({"input":2,"output":3,"cache":{"read":0}});
    let usage = Usage {
        read: 100,
        write: 1,
        ..Usage::default()
    };
    assert!(
        Prices::parse(&price, MissingCache::Unknown)?
            .estimate(usage)
            .is_err()
    );
    let fallback = Prices::parse(&price, MissingCache::Input)?;
    assert!((fallback.estimate(usage)? - 0.000_002).abs() < 1e-12);
    for bad in [
        json!([]),
        json!([price, price]),
        json!({"input":-1,"output":2}),
        json!({"tier":{"type":"context","size":20},"input":1,"output":1}),
        json!([price,{"input":1,"output":1,"tier":{"type":"other","size":10}}]),
    ] {
        assert!(Prices::parse(&bad, MissingCache::Unknown).is_err());
    }
    Ok(())
}

#[test]
fn native_caps_follow_provider_aliases_and_the_current_auth_method() -> Result<(), Invalid> {
    let mut model = json!({
        "providerID":"gateway","id":"alias","modelID":"org/gpt-6.1-terra-fast",
        "limit":{"context":1_000_000,"input":900_000,"output":32_000}
    });
    let full = model["limit"].clone();
    let wide = json!({"context":532_000,"input":500_000,"output":32_000});
    let narrow = json!({"context":304_000,"input":272_000,"output":32_000});
    assert_eq!(opencode_limits(&model, None)?, wide);
    model["modelID"] = json!("deployment");
    model["id"] = json!("us.gpt-7-sol");
    assert_eq!(opencode_limits(&model, None)?, wide);
    for alias in [
        "gpt-6.0-terra",
        "gpt-6.1-solstice",
        "mygpt-7-sol",
        "gpt-7-sol_v2",
    ] {
        model["id"] = json!(alias);
        assert_eq!(opencode_limits(&model, Some("chatgpt-browser"))?, full);
    }
    model["providerID"] = json!("openai");
    for method in [
        "chatgpt-browser",
        "chatgpt-token-sharing",
        "chatgpt-headless",
    ] {
        for id in ["gpt-6.2-astra", "gpt-6", "gpt-5.6-sol"] {
            model["modelID"] = json!(id);
            assert_eq!(opencode_limits(&model, Some(method))?, narrow);
            assert_eq!(opencode_limits(&model, None)?, full);
        }
        model["modelID"] = json!("gpt-6.1");
        assert_eq!(opencode_limits(&model, Some(method))?, wide);
        assert_eq!(opencode_limits(&model, Some("another"))?, full);
    }
    assert_eq!(model["limit"], full);
    model["limit"]["input"] = json!(8192);
    assert_eq!(
        opencode_limits(&model, Some("chatgpt-browser"))?,
        model["limit"]
    );
    Ok(())
}

#[test]
fn explicit_configuration_applies_after_the_context_plugin() -> Result<(), Invalid> {
    use canonic_agent_kit::opencode::models::pricing::configured_limits;
    let original = json!({
        "providerID":"gateway","id":"gpt-6.1-terra",
        "limit":{"context":64_000,"output":32_000}
    });
    let context = json!({"context":1_000_000});
    let partial = configured_limits(&original, None, &context)?;
    assert_eq!(
        partial,
        json!({"context":1_000_000,"input":500_000,"output":32_000})
    );
    let override_both = json!({"context":1_000_000,"input":900_000});
    let limits = configured_limits(&original, None, &override_both)?;
    assert_eq!(limits["input"], 900_000);
    assert_eq!(Window::EXTENDED.budget(&limits, 8192)?, 500_000);
    assert_eq!(original["limit"]["context"], 64_000);
    assert!(configured_limits(&json!([]), None, &context).is_err());
    for invalid in [json!({"input":0}), json!({"cost":2}), json!(null)] {
        assert!(configured_limits(&original, None, &invalid).is_err());
    }
    Ok(())
}

#[test]
fn a_discount_ending_is_not_an_increase_over_the_base_rate() -> Result<(), Invalid> {
    let mut model = json!({
        "providerID":"custom","id":"ordinary","family":"gpt-nano",
        "limit":{"context":64_000,"output":8192},
        "cost":[
            {"input":3,"output":6,"cache":{"read":1,"write":2}},
            {"input":1,"output":5,"tier":{"type":"context","size":1000}},
            {"input":3,"output":6,"tier":{"type":"context","size":2000}},
            {"input":3,"output":6,"cache":{"read":2,"write":2},"tier":{"type":"context","size":60_000}}
        ]
    });
    let limits = opencode_limits(&model, None)?;
    assert_eq!(limits["input"], 60_000);
    assert_eq!(limits["context"], 64_000);
    assert_eq!(Window::Catalog.budget(&limits, 8192)?, 55_808);
    model["family"] = json!("other");
    assert_eq!(opencode_limits(&model, None)?, model["limit"]);
    model["limit"]["context"] = json!(-1);
    assert!(opencode_limits(&model, None).is_err());
    Ok(())
}

#[test]
fn input_limits_are_chosen_per_dispatch_before_reserving_context() -> Result<(), Invalid> {
    let rates = Prices::parse(
        &json!([
            {"input":3,"output":6},
            {"tier":{"type":"context","size":350_000},"input":2,"output":8},
            {"tier":{"type":"context","size":300_000},"input":2,"output":6}
        ]),
        MissingCache::Input,
    )?;
    assert_eq!(rates.first_increase(), Some(350_000));
    let limits = json!({"context":512_000,"input":510_000,"output":64000});
    assert_eq!(Window::Catalog.budget(&limits, 1000)?, 510_000);
    assert_eq!(Window::STANDARD.budget(&limits, 1000)?, 272_000);
    assert_eq!(Window::EXTENDED.budget(&limits, 1000)?, 500_000);
    assert_eq!(Window::EXTENDED.budget(&limits, 64_000)?, 448_000);
    assert_eq!(
        Window::BeforeIncrease(&rates).budget(&limits, 1000)?,
        350_000
    );
    assert!(Window::Catalog.budget(&limits, 64_001).is_err());
    assert!(Window::Cap(0).budget(&limits, 1).is_err());
    Ok(())
}
