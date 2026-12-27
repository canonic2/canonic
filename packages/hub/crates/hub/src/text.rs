//! Plain-text boundaries for external fields and multiline terminal output.
pub(crate) fn escape_controls(text: &str) -> String {
    text.chars()
        .map(|character| {
            if character.is_control() {
                character.escape_default().to_string()
            } else {
                character.to_string()
            }
        })
        .collect()
}

/// Escapes controls within each line while keeping the line breaks.
pub(crate) fn escape_lines(text: &str) -> String {
    text.lines()
        .map(escape_controls)
        .collect::<Vec<_>>()
        .join("\n")
}
