/// Start one trace without a CLI, pinned to an anonymous file owned by the test.
///
/// # Panics
/// Panics if the temporary diagnostic sink cannot be created.
#[must_use]
pub fn trace(surface: &'static str, operation: &'static str) -> shield_trace::Request {
    let file = tempfile::tempfile().expect("diagnostic fixture file");
    let writer = std::sync::Arc::new(std::sync::Mutex::new(Some((file, 0))));
    let recorder = std::sync::Arc::new(shield_trace::Recorder::new(
        writer,
        std::time::Instant::now(),
        std::time::Duration::from_millis(5),
    ));
    recorder.request(surface, operation, None, None)
}
