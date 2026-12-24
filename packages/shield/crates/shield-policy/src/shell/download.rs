//! Downloaded output that a shell or interpreter would run as code.
//!
//! The check follows literal syntax: a `curl` or `wget` that prints what it
//! fetched, and a program that reads its code from there. Programs that only
//! read the output as data are not affected.

use super::{Analysis, Node, State, bindings, redirection, report::Operation, structure};
use std::collections::BTreeSet;

/// Where a command's input or argument was downloaded from. The stricter
/// value is the greater one.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub(super) enum Download {
    /// Exactly one download, unmodified, that a rule trusts as code.
    Trusted,
    Untrusted,
}

/// Where a program takes the code it runs from.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Code {
    Stdin,
    /// The word at this index: inline code or a script path.
    Word(usize),
    /// Nothing this check follows, such as a module or a version query.
    Elsewhere,
}

/// How an interpreter's options select its code.
#[derive(Default)]
struct Grammar {
    /// Short options whose value is code.
    inline: &'static str,
    long_inline: &'static [&'static str],
    /// Short options whose value is neither code nor a script.
    values: &'static str,
    long_values: &'static [&'static str],
    /// Short options that name code elsewhere, such as `python -m`, or only
    /// check its syntax, such as `bash -n`.
    elsewhere: &'static str,
    /// Runs standard input when no script is named.
    bare_stdin: bool,
    shell: bool,
}

fn grammar(name: &str) -> Option<Grammar> {
    let stdin = Grammar {
        bare_stdin: true,
        ..Grammar::default()
    };
    Some(match name {
        "sh" | "bash" | "zsh" | "dash" | "ash" | "ksh" | "fish" | "csh" | "tcsh" => Grammar {
            inline: "c",
            values: "oO",
            elsewhere: "n",
            long_values: &["--rcfile", "--init-file"],
            shell: true,
            ..stdin
        },
        "node" | "nodejs" => Grammar {
            inline: "e",
            long_inline: &["--eval", "--print"],
            values: "rC",
            long_values: &["--require", "--import", "--loader", "--conditions"],
            elsewhere: "c",
            ..stdin
        },
        "php" => Grammar {
            inline: "r",
            values: "dcz",
            elsewhere: "l",
            ..stdin
        },
        "osascript" => Grammar {
            inline: "e",
            values: "ls",
            ..stdin
        },
        "deno" | "bun" => Grammar::default(),
        _ if !bindings::script_interpreter(name) => return None,
        _ if name.starts_with("py") => Grammar {
            inline: "c",
            values: "WX",
            elsewhere: "m",
            ..stdin
        },
        _ if name.starts_with("perl") => Grammar {
            inline: "eE",
            values: "IMm",
            ..stdin
        },
        _ if name.starts_with("ruby") => Grammar {
            inline: "e",
            values: "rIC",
            elsewhere: "c",
            ..stdin
        },
        _ if name.starts_with("lua") => Grammar {
            inline: "e",
            values: "l",
            ..stdin
        },
        _ => stdin,
    })
}

fn stdin_path(path: &str) -> bool {
    matches!(path, "-" | "/dev/stdin" | "/dev/fd/0" | "/proc/self/fd/0")
}

/// Where the command takes its code from, or `None` for a program that is
/// not a known shell or interpreter. An unresolved word is `None`.
fn code_source(words: &[Option<&str>]) -> Option<Code> {
    let name = (*words.first()?)?;
    let operand = |at: usize| match words.get(at) {
        Some(Some(path)) if stdin_path(path) => Code::Stdin,
        Some(_) => Code::Word(at),
        None => Code::Elsewhere,
    };
    if matches!(name, "eval" | "source" | ".") {
        return Some(operand(1 + usize::from(words.get(1) == Some(&Some("--")))));
    }
    let name = name.rsplit('/').next().unwrap_or(name);
    let grammar = grammar(name)?;
    let mut at = 1;
    if matches!(name, "deno" | "bun") && words.get(1) == Some(&Some("run")) {
        at = 2;
    }
    while let Some(Some(option)) = words.get(at) {
        if *option == "--" {
            at += 1;
            break;
        }
        if *option == "-" || !(option.starts_with('-') || grammar.shell && option.starts_with('+'))
        {
            break;
        }
        at += 1;
        if option.starts_with("--") {
            if matches!(*option, "--version" | "--help" | "--check") {
                return Some(Code::Elsewhere);
            }
            if grammar.long_inline.contains(option) {
                return Some(operand(at));
            }
            if grammar.long_inline.iter().any(|name| {
                option
                    .strip_prefix(name)
                    .is_some_and(|r| r.starts_with('='))
            }) {
                return Some(Code::Elsewhere);
            }
            at += usize::from(grammar.long_values.contains(option));
            continue;
        }
        for (index, flag) in option.char_indices().skip(1) {
            let last = index + flag.len_utf8() == option.len();
            if grammar.inline.contains(flag) {
                // A shell reads the script after all its options; elsewhere
                // code attached to the option is literal.
                return Some(if grammar.shell || last {
                    operand(at)
                } else {
                    Code::Elsewhere
                });
            }
            if option.starts_with('-') && grammar.elsewhere.contains(flag) {
                return Some(Code::Elsewhere);
            }
            if grammar.shell && flag == 's' {
                return Some(Code::Stdin);
            }
            if grammar.values.contains(flag) {
                at += usize::from(last);
                break;
            }
        }
    }
    Some(if words.len() <= at && grammar.bare_stdin {
        Code::Stdin
    } else {
        operand(at)
    })
}

fn literals(words: &[structure::Word]) -> Vec<Option<&str>> {
    words.iter().map(|word| word.literal.as_deref()).collect()
}

/// Whether a trusted download may be the only code this launch runs: no
/// option can load another file, and arguments go to the downloaded script.
pub(super) fn plain_stdin_launch(words: &[String]) -> bool {
    let name = words[0]
        .strip_prefix("/usr/bin/")
        .or_else(|| words[0].strip_prefix("/bin/"))
        .unwrap_or(&words[0]);
    grammar(name).is_some_and(|grammar| {
        grammar.bare_stdin
            && match words.get(1).map(String::as_str) {
                None => true,
                Some("-") => words.len() == 2,
                Some("-s") => {
                    grammar.shell
                        && words
                            .get(2)
                            .is_none_or(|word| word == "--" || !word.starts_with(['-', '+']))
                }
                Some(_) => false,
            }
    })
}

impl Analysis<'_> {
    /// The download `left` prints into a pipe. Its operations start at `start`.
    pub(super) fn downloaded(&self, operator: &str, left: &Node, start: usize) -> Option<Download> {
        // Only a discarded error stream leaves the piped body as it is.
        let plain = operator == "|"
            && matches!(left, Node::Command { redirections, .. }
            if redirections.iter().all(|redirection| {
                redirection.operator == ">"
                    && redirection.descriptor.as_deref() == Some("2")
                    && redirection.target.literal.as_deref() == Some("/dev/null")
            }));
        printed(self.operations[start..].iter(), plain)
    }

    /// The download these redirections make standard input, or `inherited`
    /// when they leave it alone. A trusted one keeps its ordinary review.
    pub(super) fn redirected_download(
        &self,
        redirections: &[structure::Redirection],
        inherited: Option<Download>,
    ) -> Option<Download> {
        if redirection::analyze(redirections).stdin
            == (redirection::Target::Inherited { descriptor: 0 })
        {
            return inherited;
        }
        let input = redirections.iter().rfind(|redirection| {
            redirection
                .descriptor
                .as_ref()
                .map_or(redirection.operator.starts_with('<'), |descriptor| {
                    descriptor.parse() == Ok(0)
                })
        })?;
        matches!(input.operator.as_str(), "<" | "<<<")
            .then(|| self.substituted_download(&input.target))
            .flatten()
            .filter(|download| *download == Download::Untrusted)
    }

    /// Output the redirections send elsewhere never reaches a reader.
    pub(super) fn discard_saved_output(&mut self, node: &Node, start: usize) {
        let (Node::Command { redirections, .. } | Node::Redirected { redirections, .. }) = node
        else {
            return;
        };
        if redirection::analyze(redirections)
            .bindings
            .get(&1)
            .is_some_and(|target| match target {
                redirection::Target::Inherited { descriptor } => *descriptor != 1,
                redirection::Target::File { path, .. } => !crate::http_client::prints_to(path),
                _ => true,
            })
        {
            for operation in &mut self.operations[start..] {
                operation.prints_download = false;
            }
        }
    }

    /// The download whose output starts this word, as in `"$(curl …)"` or
    /// `<(curl …)`. Output placed later in a word is left to ordinary review.
    pub(super) fn substituted_download(&self, word: &structure::Word) -> Option<Download> {
        let text = word.raw.trim_matches('"');
        if !["$(", "`", "<("].iter().any(|open| text.starts_with(open)) {
            return None;
        }
        let substitution = word.substitutions.first()?;
        let unit = self.source_units.iter().rposition(|unit| {
            unit.source == substitution.source
                && unit.parent.as_ref().is_some_and(|parent| {
                    parent.source_unit == self.source_unit && parent.span == substitution.span
                })
        })?;
        let whole = text.len() == substitution.span.end - substitution.span.start
            && matches!(
                self.source_units[unit].structure,
                Some(Node::Command { .. })
            );
        printed(
            self.operations
                .iter()
                .filter(|operation| self.within_unit(operation.source_unit, unit)),
            whole,
        )
    }

    fn within_unit(&self, mut unit: usize, ancestor: usize) -> bool {
        while unit > ancestor {
            let Some(parent) = &self.source_units[unit].parent else {
                return false;
            };
            unit = parent.source_unit;
        }
        unit == ancestor
    }

    /// The download this command would run as code. `words` are resolved, and
    /// their substitutions have been visited.
    pub(super) fn runs_download(
        &self,
        words: &[structure::Word],
        state: &State,
    ) -> Option<Download> {
        // A download inside a container never reaches this machine.
        if self.container {
            return None;
        }
        if words[0].literal.is_none() {
            return self.substituted_download(&words[0]);
        }
        match code_source(&literals(words))? {
            Code::Stdin => state.stdin_download,
            Code::Word(at) => self.substituted_download(&words[at]),
            Code::Elsewhere => None,
        }
    }
}

/// The strictest download among the operations. A trusted one stays trusted
/// only when nothing else could add to or change its output. A command visited
/// once for each folder it may run in is still one command.
fn printed<'a>(
    operations: impl Iterator<Item = &'a Operation>,
    sole_command: bool,
) -> Option<Download> {
    let mut commands = BTreeSet::new();
    let mut found = None;
    for operation in operations {
        if operation.request().is_some() {
            commands.insert((operation.source_unit, operation.span()));
        }
        found = found.max(operation.download());
    }
    found.map(|download| {
        if sole_command && commands.len() == 1 {
            download
        } else {
            Download::Untrusted
        }
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn interpreters_name_where_their_code_comes_from() {
        for (command, expected) in [
            ("sh", Some(Code::Stdin)),
            ("/bin/bash -s -- --yes", Some(Code::Stdin)),
            ("bash -euxo pipefail", Some(Code::Stdin)),
            ("bash -", Some(Code::Stdin)),
            ("zsh /dev/stdin", Some(Code::Stdin)),
            ("bash install.sh", Some(Code::Word(1))),
            ("bash -ec script", Some(Code::Word(2))),
            ("bash --version", Some(Code::Elsewhere)),
            ("bash -n", Some(Code::Elsewhere)),
            ("bash +n", Some(Code::Stdin)),
            ("node --check", Some(Code::Elsewhere)),
            ("ruby -c", Some(Code::Elsewhere)),
            ("php -l", Some(Code::Elsewhere)),
            ("python3 -", Some(Code::Stdin)),
            ("python3 -u", Some(Code::Stdin)),
            ("python3 -m json.tool", Some(Code::Elsewhere)),
            ("python3 -c code", Some(Code::Word(2))),
            ("python3 parse.py", Some(Code::Word(1))),
            ("node", Some(Code::Stdin)),
            ("node -pe code", Some(Code::Word(2))),
            ("node --eval code", Some(Code::Word(2))),
            ("node --require ./a.js b.js", Some(Code::Word(3))),
            ("perl -ne code", Some(Code::Word(2))),
            ("perl -MMIME::Base64 -e code", Some(Code::Word(3))),
            ("ruby -rset -e code", Some(Code::Word(3))),
            ("deno run -", Some(Code::Stdin)),
            ("deno", Some(Code::Elsewhere)),
            ("eval code", Some(Code::Word(1))),
            (". /dev/stdin", Some(Code::Stdin)),
            ("jq -r .name", None),
            ("tar -xz", None),
        ] {
            let words: Vec<_> = command.split(' ').map(Some).collect();
            assert_eq!(code_source(&words), expected, "{command}");
        }
    }
}
