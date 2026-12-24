use canonic_agent_kit::usage::{
    percentile,
    trace::{Collector, Level, Location, Span, Window},
};
use serde_json::json;
use std::{
    fs::{self, File},
    io::{self, BufReader, Read},
    time::Duration,
};

fn window() -> Window {
    Window {
        since_unix_ns: Some(0),
        slow: Duration::from_millis(10),
        capacity: 100,
        details: 2,
    }
}

fn classify(name: &str) -> Option<&'static str> {
    match name {
        "Acme.turn" => Some("turn"),
        "Acme.start" => Some("start"),
        _ => None,
    }
}

#[test]
fn rotations_share_a_cutoff_rates_and_a_private_report() {
    let root = tempfile::tempdir().expect("tempdir");
    let backup = root.path().join("trace.2");
    let active = root.path().join("trace");
    let mut old = String::from("\ninvalid\n");
    for number in 0..=10 {
        let span = json!({
            "name":"Acme.turn",
            "durationMs":number,
            "endTimeUnixNano":(number - 1).to_string(),
            "attributes":{"effect.fiber.interrupted":number == 8, "prompt":"private"},
            "exit": if number == 8 {json!({"_tag":"Failure", "cause":"private"})}
                else {json!({"_tag":"Success"})}
        });
        old.push_str(&span.to_string());
        old.push('\n');
    }
    fs::write(&backup, old).expect("backup");
    let data = [
        json!({"name":"private", "durationMs":999, "endTimeUnixNano":"70000000000"}),
        json!({"name":"Acme.start", "durationMs":10.25, "endTimeUnixNano":"60000000000",
        "status":{"code":"2", "message":"private"}, "events":[
            {"name":"private","attributes":{"effect.logLevel":"ERROR"}},
            {"name":"private","timeUnixNano":"8","attributes":{"effect.logLevel":"Warning"}},
            {"attributes":{"effect.logLevel":"private"}}
        ]}),
        json!({"name":"Acme.start", "durationMs":1, "endTimeUnixNano":"200",
            "status":{"code":"1", "message":"Interrupted"}}),
    ]
    .map(|v| v.to_string())
    .join("\r\n");
    fs::write(&active, data).expect("current");
    let mut traces = Collector::new(window());
    for (id, path) in [backup, root.path().join("trace.1"), active]
        .iter()
        .enumerate()
    {
        let result = traces.read(id, File::open(path).map(BufReader::new), 512, classify);
        if id == 1 {
            assert_eq!(result, Err(io::ErrorKind::NotFound));
        } else {
            result.expect("authorized rotation");
        }
    }
    let report = traces.finish();
    assert_eq!(report.counts.recorded, 12);
    assert_eq!(report.counts.excluded, 2);
    assert_eq!(report.counts.malformed, 1);
    assert_eq!(report.counts.missing_sources, 1);
    assert_eq!(report.counts.read_errors, 0);
    assert_eq!(report.counts.failed, 2);
    assert_eq!(report.counts.interrupted, 2);
    assert_eq!(report.counts.slow, 2);
    assert_eq!(report.first_end_unix_ns, Some(0));
    assert_eq!(report.last_end_unix_ns, Some(60_000_000_000));
    let turns = &report.operations[0];
    assert_eq!(turns.operation, "turn");
    assert_eq!((turns.count, turns.per_minute), (10, Some(10.0)));
    assert_eq!(turns.p50, Duration::from_millis(5));
    assert_eq!(turns.p90, Duration::from_millis(9));
    assert_eq!(turns.max, Duration::from_millis(10));
    assert_eq!((turns.interruptions, turns.failures), (1, 1));
    assert_eq!(
        report.slowest[0].span.duration,
        Duration::from_micros(10_250)
    );
    assert_eq!(
        report.latest_failures[0].location,
        Location { source: 2, line: 2 }
    );
    assert_eq!(report.latest_failures[1].location.source, 0);
    assert_eq!(report.log_levels[&Level::Other], 1);
    assert_eq!(report.latest_alerts[0].at_unix_ns, 60_000_000_000);
    assert_eq!(report.latest_alerts[1].index, 1);
    assert!(!format!("{report:?}").contains("private"));
}

struct Broken;

impl Read for Broken {
    fn read(&mut self, _: &mut [u8]) -> io::Result<usize> {
        Err(io::Error::other("private path"))
    }
}

#[test]
fn read_failure_preserves_complete_lines_and_does_not_splice_sources() {
    let mut collector = Collector::new(window());
    let bytes = b"{\"name\":\"Acme.turn\",\"durationMs\":7,\"endTimeUnixNano\":\"4\"}\n{\"";
    let input = BufReader::new(bytes.as_slice().chain(Broken));
    assert_eq!(
        collector.read(0, Ok(input), 100, classify),
        Err(io::ErrorKind::Other)
    );
    let line = r#"{"name":"Acme.turn","durationMs":11,"endTimeUnixNano":"4","exit":{"_tag":"Interrupted"}}"#;
    let next = format!("{}{line}\n{line}\n", "x".repeat(32_000));
    let reader = BufReader::with_capacity(7, next.as_bytes());
    collector
        .read(1, Ok(reader), line.len(), classify)
        .expect("second file");
    let report = collector.finish();
    assert_eq!(report.counts.read_errors, 1);
    assert_eq!(report.counts.oversized, 1);
    assert_eq!(report.counts.malformed, 0);
    assert_eq!(report.counts.interrupted, 1);
    assert_eq!(report.operations[0].count, 2);
    assert_eq!(report.operations[0].per_minute, None);
    assert_eq!(report.slowest[0].location, Location { source: 1, line: 2 });
}

#[test]
fn invalid_or_out_of_range_times_cannot_shift_rates() {
    let mut collector = Collector::new(window());
    let lines = [
        json!({"name":"Acme.turn", "durationMs":1, "endTimeUnixNano":"8640000000000000000001"}),
        json!({"name":"Acme.turn", "durationMs":-1, "endTimeUnixNano":"0"}),
        json!({"name":"Acme.turn", "durationMs":1, "endTimeUnixNano":3}),
        json!({"name":"Acme.turn", "durationMs":1, "endTimeUnixNano":"0", "status":{"code":2}}),
        json!({"name":"Acme.turn", "durationMs":1, "endTimeUnixNano":"0", "exit":{}}),
    ]
    .map(|v| v.to_string())
    .join("\n");
    collector
        .read(0, Ok(lines.as_bytes()), 256, classify)
        .expect("scan");
    let report = collector.finish();
    assert_eq!(report.counts.malformed, 5);
    assert!(report.operations.is_empty());
    assert_eq!(report.first_end_unix_ns, None);
}

#[test]
fn detail_rankings_keep_stable_ties_within_a_bounded_window() {
    let mut collector = Collector::new(Window {
        capacity: 1_000,
        ..window()
    });
    for line in 1_usize..=10_000 {
        collector.record(
            if line % 2 == 0 { "turn" } else { "start" },
            Span {
                end_unix_ns: 10_000 - i128::try_from(line).expect("fits"),
                duration: Duration::from_millis((line % 20) as u64),
                failed: true,
                interrupted: false,
            },
            Location { source: 1, line },
        );
    }
    let result = collector.finish();
    assert_eq!(result.counts.over_capacity, 9_000);
    assert_eq!(result.operations[0].operation, "start");
    assert_eq!(result.operations[0].count, 500);
    assert_eq!(
        result
            .slowest
            .iter()
            .map(|v| v.location.line)
            .collect::<Vec<_>>(),
        [19, 39]
    );
    assert_eq!(
        result
            .latest_failures
            .iter()
            .map(|v| v.location.line)
            .collect::<Vec<_>>(),
        [1, 2]
    );
}

#[test]
fn reports_use_nearest_rank_even_for_incomplete_hundreds() {
    let sorted = (1..=101).collect::<Vec<_>>();
    assert_eq!(percentile(&sorted, 90), Some(91));
    assert_eq!(percentile(&sorted, 100), Some(101));
    assert_eq!(percentile(&sorted, 0), None);
    assert_eq!(percentile(&sorted, 101), None);
    assert_eq!(percentile::<u64>(&[], 50), None);
}
