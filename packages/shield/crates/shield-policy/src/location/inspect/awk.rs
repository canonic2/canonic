//! Recognizes inline awk programs that only filter text.
//!
//! Awk changes files only by running a command (`system`, `|`), redirecting
//! `print` or `printf` (`>`, `>>`), or loading code (`@`, `-f`). The scan tells
//! those apart from comparisons, logical OR, strings and regular expressions. A
//! program whose tokens it can't tell apart counts as one that may change files.

/// Whether `awk` runs an inline program that only reads and prints. Awk stops
/// reading options at the program, so later words are inputs or assignments.
pub(in crate::location) fn filters(arguments: &[String]) -> bool {
    let mut words = arguments.iter().map(String::as_str);
    while let Some(word) = words.next() {
        match word {
            "-F" | "-v" => {
                words.next();
            }
            "--" => return words.next().is_some_and(only_filters),
            _ if word.starts_with("-F") || word.starts_with("-v") => {}
            _ => return !word.starts_with('-') && only_filters(word),
        }
    }
    false
}

/// What the token before a `/` makes of it.
#[derive(Clone, Copy, PartialEq)]
enum Slash {
    Regex,
    Division,
    /// Awks differ, or the scan can't tell.
    Either,
}

fn only_filters(program: &str) -> bool {
    let mut rest = program;
    let mut slash = Slash::Regex;
    // The open brackets, and whether each holds the condition of a statement.
    let mut open = Vec::new();
    let mut condition = false;
    // The bracket depth of the `print` or `printf` whose expressions are being
    // read. There, a `>` outside further brackets names an output file.
    let mut printing: Option<usize> = None;
    while let Some(first) = rest.chars().next() {
        let tail = &rest[first.len_utf8()..];
        (rest, slash) = match first {
            ' ' | '\t' | '\r' => (tail, slash),
            '\\' => match tail.strip_prefix('\n') {
                Some(tail) => (tail, slash),
                None => return false,
            },
            '#' => (tail.find('\n').map_or("", |end| &tail[end..]), slash),
            '"' => match string_end(tail) {
                Some(tail) => (tail, Slash::Division),
                None => return false,
            },
            '/' if slash == Slash::Regex => match regex_end(tail) {
                Some(tail) => (tail, Slash::Division),
                None => return false,
            },
            // A second slash on the line could end a regex started here.
            '/' if slash == Slash::Either
                && tail.lines().next().is_some_and(|line| line.contains('/')) =>
            {
                return false;
            }
            '(' | '[' => {
                open.push(std::mem::take(&mut condition));
                (tail, Slash::Regex)
            }
            // A condition ends where a statement starts. Other brackets end a value.
            ')' | ']' => match open.pop() {
                Some(true) => (tail, Slash::Either),
                _ => (tail, Slash::Division),
            },
            ';' | '}' => {
                printing = None;
                (tail, Slash::Regex)
            }
            '|' => match tail.strip_prefix('|') {
                Some(tail) => (tail, Slash::Regex),
                None => return false,
            },
            '>' => match tail.strip_prefix('=') {
                Some(tail) => (tail, Slash::Regex),
                None if tail.starts_with('>') || printing.is_some_and(|at| open.len() <= at) => {
                    return false;
                }
                None => (tail, Slash::Regex),
            },
            '+' | '-' => match tail.strip_prefix(first) {
                Some(tail) => (tail, Slash::Either),
                None => (tail, Slash::Regex),
            },
            '@' => return false,
            _ if word_character(first) => {
                let end = rest.find(|c| !word_character(c)).unwrap_or(rest.len());
                let word = &rest[..end];
                // Awk also reads `1system` as a number and a call.
                if word.trim_start_matches(|c: char| c == '.' || c.is_ascii_hexdigit() || c == 'x')
                    == "system"
                {
                    return false;
                }
                condition = matches!(word, "if" | "while" | "for" | "switch");
                let slash = match word {
                    "print" | "printf" => {
                        printing = Some(open.len());
                        Slash::Regex
                    }
                    "return" | "exit" | "else" | "do" | "in" | "case" => Slash::Regex,
                    "getline" => Slash::Either,
                    _ => Slash::Division,
                };
                (&rest[end..], slash)
            }
            _ => (tail, Slash::Regex),
        };
    }
    true
}

fn word_character(c: char) -> bool {
    c.is_ascii_alphanumeric() || c == '_' || c == '.'
}

/// The text after the quote that closes a string.
fn string_end(text: &str) -> Option<&str> {
    let mut chars = text.char_indices();
    while let Some((at, c)) = chars.next() {
        match c {
            '"' => return Some(&text[at + 1..]),
            '\n' => return None,
            '\\' => {
                chars.next();
            }
            _ => {}
        }
    }
    None
}

/// The text after the slash that closes a regular expression. Awks disagree
/// about a slash inside a bracket expression, so that has no known end.
fn regex_end(text: &str) -> Option<&str> {
    let mut brackets = 0usize;
    let mut chars = text.char_indices();
    while let Some((at, c)) = chars.next() {
        match c {
            '/' => return (brackets == 0).then(|| &text[at + 1..]),
            '\n' => return None,
            '\\' => {
                chars.next();
            }
            '[' => {
                brackets += 1;
                // A `]` right after `[` or `[^` is an ordinary character.
                let inside = &text[at + 1..];
                if inside.starts_with("^]") {
                    chars.nth(1);
                } else if inside.starts_with(']') {
                    chars.next();
                }
            }
            ']' => brackets = brackets.saturating_sub(1),
            _ => {}
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use super::filters;

    fn args(words: &[&str]) -> Vec<String> {
        words.iter().map(|word| (*word).to_owned()).collect()
    }

    #[test]
    fn awk_accepts_programs_that_only_filter_text() {
        for program in [
            "NR<3",
            "{print $1}",
            "$1==\"a\"{print $1}",
            "$8>\"21:20:00\"{print $8,$NF}",
            "$3 > 100 || $4 >= 5 {print $1, $2}",
            "!seen[$0]++",
            "/red|green/ {print $2}",
            "$1 ~ /^a>b|c$/ && !/system/",
            "/[^]|>]+/ {n++} END {print n}",
            "/[[:alpha:]]|[0-9]/",
            "{print \"a > b | c\", \"\\\"|\"}",
            "{print ($1 > 2), a[$1 > 3]}",
            "{s += $1 / 2; t = (s) / 4} END {printf \"%d\\n\", s / NR}",
            "{s[$1]+=$2; n[$1]++} END {for (k in s) print k, s[k]/n[k], n[k]/NR}",
            "{if ($1 > 10 || $2 > 20) print}",
            "{if (($1)/2 > ($2)/3) print}",
            "# a | b > c\n{print $1}\n$2 > 5 {n++}",
            "NR==1{getline;print}",
            "{print length(system_name)}",
        ] {
            assert!(filters(&args(&[program, "notes.txt"])), "{program}");
        }
        for leading in [
            &["-F:", "-v", "n=a|b", "{print $1}"][..],
            &["-F", "|", "-vn=2", "{print $1}", "notes.txt"],
            &["-F,", "--", "{print $1}"],
        ] {
            assert!(filters(&args(leading)), "{leading:?}");
        }
    }

    #[test]
    fn awk_rejects_commands_outputs_loaded_code_and_unclear_programs() {
        for program in [
            "{system(\"id\")}",
            "BEGIN{system (\"id\")}",
            "{x = 1system(\"id\")}",
            "{print $1 > \"out\"}",
            "{print > $1}",
            "{print $1 >> \"out\"}",
            "{printf(\"%s\", $1) > \"out\"}",
            "{print $1,\n$2 > \"out\"}",
            "{print a[1] > \"out\"}",
            "{if ($1 > 2) print > \"out\"}",
            "{print /a\"/ > \"out\"}",
            "{print | \"sh\"}",
            "{\"id\" | getline x}",
            "{print |& \"sh\"}",
            "@load \"filefuncs\"",
            "{f = \"system\"; @f(\"id\")}",
            // Awks end these regular expressions at different slashes.
            "/[/]/ {print > \"out\"}",
            "{if (x) /\"/; system(\"id\") /\"/}",
            "{while ((x)) /\"/; system(\"id\") /\"/}",
            "{print \"open}",
            "/open",
        ] {
            assert!(!filters(&args(&[program])), "{program}");
        }
        for words in [
            &[][..],
            &["-f", "prog.awk"],
            &["-i", "inplace", "{print}"],
            &["-v"],
            &["-F:"],
            &["--"],
            &["--include=x", "{print}"],
        ] {
            assert!(!filters(&args(words)), "{words:?}");
        }
    }
}
