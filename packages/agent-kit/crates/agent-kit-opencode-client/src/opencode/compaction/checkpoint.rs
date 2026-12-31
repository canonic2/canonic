//! Optional structural checkpoint markup. All prose comes from the caller.
use std::fmt::Write;

const TAGS: [&str; 5] = [
    "conversation-checkpoint",
    "summary",
    "recent-context",
    "subagents",
    "background-work",
];

/// Escape closing tags in one untrusted field. This protects the
/// section structure only. Continue treating the content as untrusted.
#[must_use]
pub fn escape(mut input: &str) -> String {
    let mut output = String::with_capacity(input.len());
    while let Some((before, tail)) = input.split_once("</") {
        output.push_str(before);
        let matches = TAGS.iter().any(|tag| {
            tail.get(..tag.len())
                .is_some_and(|name| name.eq_ignore_ascii_case(tag))
                && tail[tag.len()..]
                    .chars()
                    .next()
                    .is_some_and(|c| c.is_whitespace() || matches!(c, '\u{feff}' | '/' | '>'))
        });
        if matches {
            let Some((inner, rest)) = tail.split_once('>') else {
                output.push_str("</");
                output.push_str(tail);
                return output;
            };
            output.push_str("&lt;/");
            output.push_str(inner);
            output.push_str("&gt;");
            input = rest;
        } else {
            output.push_str("</");
            input = tail;
        }
    }
    output.push_str(input);
    output
}

/// Supply raw section bodies, excluding their enclosing tags.
/// Format job and subagent entries under the host's own disclosure rules.
#[derive(Default)]
pub struct Sections<'a> {
    pub summary: &'a str,
    pub recent: Option<&'a str>,
    pub subagents: Option<&'a str>,
    pub background: Option<&'a str>,
}

impl Sections<'_> {
    /// Emit only the selected section wrappers. Pass your own guidance
    /// or omit it. The result does not choose a role or dispatch a prompt.
    #[must_use]
    pub fn render(&self, guidance: Option<&str>) -> String {
        let mut output = String::from("<conversation-checkpoint>");
        if let Some(t) = guidance.filter(|s| !s.is_empty()) {
            output.push('\n');
            output.push_str(&escape(t));
        }
        for (tag, body) in TAGS[1..].iter().zip([
            Some(self.summary),
            self.recent,
            self.subagents,
            self.background,
        ]) {
            if let Some(value) = body {
                let _ = write!(output, "\n\n<{tag}>\n{}\n</{tag}>", escape(value));
            }
        }
        output.push_str("\n</conversation-checkpoint>");
        output
    }
}
