//! Public usage behavior with supplied counters and rates. No local profiles.
use canonic_agent_kit::usage::{
    Agent, Coverage, ModelFilter, Normalized, Report, Selector, Summary, Tokens,
    pricing::{Card, Rates, Sample, Source, Speed, Tier},
};
use std::collections::{BTreeMap, BTreeSet};

fn rates(input: f64) -> Rates {
    Rates {
        input,
        output: 8.0,
        read: Some(input / 4.0),
        write: Some(6.0),
        write_hour: Some(10.0),
    }
}

fn sample(input: u64, read: u64) -> Sample {
    Sample {
        tokens: Normalized::from_raw(
            Agent::CLAUDE,
            Tokens {
                input: Some(input),
                cache_read_input: Some(read),
                ..Tokens::default()
            },
        ),
        ..Sample::default()
    }
}

fn close(actual: f64, expected: f64) {
    assert!((actual - expected).abs() < 1e-10, "{actual} != {expected}");
}

#[test]
fn summary_ignores_unmeasured_values_and_counts_each_provider_once() {
    let raw = Tokens {
        input: Some(100),
        cache_read_input: Some(90),
        output: Some(40),
        reasoning_output: Some(10),
        ..Tokens::default()
    };
    let mut summary = Summary::default();
    assert!(
        summary
            .record(Agent::CLAUDE, raw, Coverage::Unknown)
            .is_none()
    );
    let codex = summary
        .record(Agent::CODEX, raw, Coverage::Complete)
        .unwrap();
    assert_eq!(codex.total, 140);
    let acp = summary
        .record(Agent::GEMINI, raw, Coverage::Complete)
        .unwrap();
    assert_eq!(acp.total, 240);
    let (coverage, rows) = summary.finish(0);
    assert_eq!(coverage, Coverage::Partial);
    let totals = rows.unwrap();
    assert_eq!(
        (totals.total, totals.output, totals.reasoning_output),
        (380, 90, 20)
    );
    assert_eq!(Summary::default().finish(3), (Coverage::Unknown, None));
    let mut measured = Summary::default();
    measured.record(Agent::CODEX, Tokens::default(), Coverage::Complete);
    assert_eq!(
        measured.finish(1),
        (Coverage::Partial, Some(Normalized::default()))
    );
}

#[test]
fn an_average_prompt_must_exceed_the_threshold_before_the_whole_request_changes_tier() {
    let tier = Tier {
        standard: rates(6.0),
        fast: Some(rates(9.0)),
        ultrafast: None,
    };
    let card = Card {
        base: Tier {
            standard: rates(2.0),
            fast: None,
            ultrafast: Some(rates(12.0)),
        },
        above: BTreeMap::from([(500_000, tier)]),
    };
    let mut request = sample(1_000_000, 0);
    request.calls = 2;
    request.speed = Speed::Fast;
    close(request.quote(Some(&card), None).unwrap().usd.unwrap(), 2.0);
    let mut over = sample(1_000_001, 0);
    over.calls = 2;
    over.speed = Speed::Fast;
    let quote = over.quote(Some(&card), None).unwrap();
    close(quote.usd.unwrap(), 9.000_009);
    close(quote.premium_usd, 3.000_003);
    over.speed = Speed::Ultrafast;
    close(
        over.quote(Some(&card), None).unwrap().premium_usd,
        6.000_006,
    );
}

#[test]
fn reported_totals_scale_categories_while_custom_prices_replace_the_report() {
    let card = Card::flat(rates(4.0));
    let mut request = Sample {
        tokens: Normalized::from_raw(
            Agent::CLAUDE,
            Tokens {
                input: Some(1_000_000),
                cache_read_input: Some(1_000_000),
                cache_write_input: Some(1_000_000),
                output: Some(1_000_000),
                ..Tokens::default()
            },
        ),
        one_hour_writes: 500_000,
        reported_usd: Some(10.5),
        ..Sample::default()
    };
    let quote = request.quote(Some(&card), None).unwrap();
    assert_eq!(quote.source, Source::Reported);
    let parts = quote.categories.unwrap();
    close(parts.input, 2.0);
    close(parts.output, 4.0);
    close(parts.read, 0.5);
    close(parts.write, 4.0);
    close(quote.savings_usd.unwrap(), 3.0);
    let custom = request.quote(None, Some(&card)).unwrap();
    assert_eq!(custom.source, Source::Estimated);
    close(custom.usd.unwrap(), 21.0);
    request.one_hour_writes = u64::MAX;
    close(request.quote(None, Some(&card)).unwrap().usd.unwrap(), 23.0);
    let unsplit = request.quote(None, None).unwrap();
    assert!(unsplit.categories.is_none() && unsplit.savings_usd.is_none());
    close(unsplit.usd.unwrap(), 10.5);
}

#[test]
fn mixed_cost_evidence_keeps_unpriced_and_partially_priced_cache_reads_visible() {
    let mut report = Report::default();
    let mut row = sample(0, 1_000_000);
    let card = Card::flat(rates(4.0));
    let missing = Card::flat(Rates {
        read: None,
        ..rates(4.0)
    });
    let record = |report: &mut Report, row: Sample, card: Option<&Card>| {
        report
            .record("today", "acme", "model", row, |_, _| (card, None))
            .unwrap()
            .unwrap()
    };
    let unknown = record(&mut report, row, None);
    assert_eq!(unknown.source, Source::Unpriced);
    assert!(unknown.usd.is_none());
    close(record(&mut report, row, Some(&missing)).usd.unwrap(), 4.0);
    assert_eq!(
        report.buckets().next().unwrap().3.savings(),
        (Coverage::Unknown, None)
    );
    record(&mut report, row, Some(&card));
    row.reported_usd = Some(5.0);
    record(&mut report, row, None);
    let bucket = report.buckets().next().unwrap().3;
    assert_eq!(
        (
            bucket.records,
            bucket.unpriced_records,
            bucket.reported_records
        ),
        (4, 1, 1)
    );
    assert_eq!(bucket.unpriced_tokens, 1_000_000);
    close(bucket.usd, 10.0);
    close(bucket.unsplit_usd, 5.0);
    let (coverage, known) = bucket.savings();
    assert_eq!(coverage, Coverage::Partial);
    close(known.unwrap(), 3.0);
}

#[test]
fn provider_selection_treats_unknown_filter_fields_as_errors() {
    let selected: ModelFilter = serde_json::from_str(
        r#"{"include":[{"provider":"lab","model":"preview"},{"model":"open"}],
            "exclude":[{"provider":"test","model":"open"}]}"#,
    )
    .unwrap();
    assert!(selected.accepts("lab", "preview"));
    assert!(!selected.accepts("other", "preview"));
    assert!(selected.accepts("other", "open"));
    assert!(!selected.accepts("test", "open"));
    assert!(serde_json::from_str::<ModelFilter>(r#"{"omit":[]}"#).is_err());
}

#[test]
fn exclusions_precede_aliases_and_cycles_do_not_merge_records() {
    let filter = ModelFilter {
        include: None,
        exclude: BTreeSet::from([Selector {
            provider: Some("acme".into()),
            model: "old".into(),
        }]),
    };
    let aliases = BTreeMap::from([
        ("old".into(), "preview".into()),
        ("preview".into(), "stable".into()),
        ("first".into(), "second".into()),
        ("second".into(), "first".into()),
        ("third".into(), "first".into()),
    ]);
    let mut report = Report::new(filter, &aliases);
    assert!(
        report
            .record("day", "acme", " old ", sample(1, 0), |_, _| panic!(
                "excluded"
            ))
            .unwrap()
            .is_none()
    );
    for model in ["old", "preview", "stable", "first", "second", "third"] {
        report
            .record("day", "other", model, sample(1, 0), |_, target| {
                assert!(!matches!(target, "old" | "preview"));
                (None, None)
            })
            .unwrap();
    }
    let totals: Vec<_> = report
        .buckets()
        .map(|(_, _, id, b)| (id, b.records))
        .collect();
    assert_eq!(
        totals,
        [("first", 1), ("second", 1), ("stable", 3), ("third", 1)]
    );
    assert!(
        !ModelFilter {
            include: Some(BTreeSet::new()),
            ..ModelFilter::default()
        }
        .accepts("acme", "any")
    );
}

#[test]
fn rejected_and_overflowing_updates_do_not_partially_publish() {
    let mut report = Report::default();
    let mut row = sample(0, 0);
    for value in [f64::NAN, -1.0, f64::INFINITY] {
        row.reported_usd = Some(value);
        assert!(
            report
                .record("day", "p", "m", row, |_, _| (None, None))
                .is_err()
        );
    }
    assert_eq!(report.buckets().count(), 0);
    row.reported_usd = Some(f64::MAX);
    report
        .record("day", "p", "m", row, |_, _| (None, None))
        .unwrap();
    assert!(
        report
            .record("day", "p", "m", row, |_, _| (None, None))
            .is_err()
    );
    assert_eq!(report.buckets().next().unwrap().3.records, 1);
    let over = sample(u64::MAX, 1);
    assert!(over.quote(None, None).is_err());
    report
        .record("day", "p", "n", sample(u64::MAX, 0), |_, _| (None, None))
        .unwrap();
    assert!(
        report
            .record("day", "p", "n", sample(1, 0), |_, _| (None, None))
            .is_err()
    );
    assert_eq!(report.buckets().last().unwrap().3.records, 1);
}
