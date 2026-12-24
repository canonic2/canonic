//! Conservative static command and directory extraction. The result is
//! evidence for a permission review, never an execution sandbox.
use super::Dialect;

pub struct Command<'a> {
    pub source: &'a str,
    pub words: Vec<String>,
}

impl Command<'_> {
    pub(super) fn changes_directory(&self, dialect: Dialect) -> bool {
        let program = &self.words[0];
        if dialect == Dialect::PowerShell {
            matches!(
                program.to_ascii_lowercase().as_str(),
                "cd" | "chdir" | "set-location" | "sl"
            )
        } else {
            program == "cd"
        }
    }

    pub(super) fn destination(&self) -> Option<&str> {
        match self.words.as_slice() {
            [_, path] if !path.starts_with('-') => Some(path),
            [_, flag, path]
                if flag == "--"
                    || flag.eq_ignore_ascii_case("-path")
                    || flag.eq_ignore_ascii_case("-literalpath") =>
            {
                Some(path)
            }
            _ => None,
        }
    }

    fn static_program(&self, dialect: Dialect) -> bool {
        let name = &self.words[0];
        let leaf = name
            .rsplit(['/', '\\'])
            .next()
            .unwrap_or_default()
            .to_ascii_lowercase();
        let program = leaf.strip_suffix(".exe").unwrap_or(&leaf);
        let simple = name
            .bytes()
            .all(|c| c.is_ascii_alphanumeric() || b"_-./:\\".contains(&c));
        simple
            && !name.is_empty()
            && !self.source.contains('\t')
            && self.source.split_whitespace().next() == Some(name.as_str())
            && !matches!(
                program,
                "." | "source"
                    | "eval"
                    | "exec"
                    | "command"
                    | "env"
                    | "sudo"
                    | "doas"
                    | "sh"
                    | "dash"
                    | "zsh"
                    | "bash"
                    | "ksh"
                    | "fish"
                    | "pwsh"
                    | "powershell"
                    | "cmd"
                    | "iex"
                    | "invoke-expression"
                    | "invoke-command"
                    | "start-process"
                    | "pushd"
                    | "popd"
                    | "push-location"
                    | "pop-location"
                    | "for"
                    | "if"
                    | "while"
                    | "until"
                    | "case"
                    | "function"
                    | "time"
                    | "trap"
                    | "nohup"
                    | "xargs"
            )
            && (!self.changes_directory(dialect) || self.destination().is_some())
    }
}

fn word(
    input: &mut std::iter::Peekable<std::str::CharIndices<'_>>,
    dialect: Dialect,
) -> Option<String> {
    let mut quote = None;
    let mut output = String::new();
    let ps = dialect == Dialect::PowerShell;
    while let Some(&(_, c)) = input.peek() {
        if quote.is_none() && matches!(c, ' ' | '\t' | '\r' | '\n' | '|' | '&' | ';') {
            break;
        }
        input.next();
        match c {
            '\'' | '"' if quote.is_none() => quote = Some(c),
            _ if quote == Some(c) => {
                if ps && c == '\'' && input.next_if(|(_, next)| *next == '\'').is_some() {
                    output.push(c);
                } else {
                    quote = None;
                }
            }
            '$' | '\x60' if quote != Some('\'') => return None,
            '\\' if !ps && quote != Some('\'') => {
                let (_, escaped) = input.next()?;
                if matches!(escaped, '\n' | '\r') {
                    return None;
                }
                if quote.is_some() && !matches!(escaped, '\\' | '"' | '$' | '\x60') {
                    output.push('\\');
                }
                output.push(escaped);
            }
            '#' | '<' | '>' | '(' | ')' | '{' | '}' | '!' | '*' | '?' | '[' | ']'
                if quote.is_none() =>
            {
                return None;
            }
            '@' | '%' if ps && quote.is_none() => return None,
            _ if c.is_control() => return None,
            _ => output.push(c),
        }
    }
    quote.is_none().then_some(output)
}

/// Split literal pipelines and command lists without invoking the shell.
/// Return no partial list on dynamic syntax, incomplete quoting, syntax
/// outside the supported subset or input beyond the static scan budget.
/// Hosts may supply a richer scanner for their own shell.
#[must_use]
pub fn scan(source: &str, dialect: Dialect) -> Option<Vec<Command<'_>>> {
    if source.len() > 256 * 1024 {
        return None;
    }
    let mut input = source.char_indices().peekable();
    let mut commands = Vec::new();
    let mut dependency = false;
    let mut changed_directory = false;
    loop {
        while input.next_if(|(_, c)| c.is_ascii_whitespace()).is_some() {}
        let Some(&(start, _)) = input.peek() else {
            break;
        };
        let mut words = Vec::new();
        while input
            .peek()
            .is_some_and(|(_, c)| !matches!(c, '\n' | '\r' | '|' | '&' | ';'))
        {
            if words.len() >= 4096 {
                return None;
            }
            words.push(word(&mut input, dialect)?);
            while input.next_if(|(_, c)| matches!(c, ' ' | '\t')).is_some() {}
        }
        if words.is_empty() || commands.len() >= 256 {
            return None;
        }
        let end = input.peek().map_or(source.len(), |(i, _)| *i);
        let command = Command {
            source: source[start..end].trim_end(),
            words,
        };
        if !command.static_program(dialect) {
            return None;
        }
        let next = match input.next() {
            None | Some((_, '\n' | '\r' | ';')) => None,
            Some((_, '&')) => {
                input.next_if(|(_, c)| *c == '&')?;
                Some("&&")
            }
            Some((_, '|')) => {
                if input.next_if(|(_, c)| *c == '|').is_some() {
                    Some("||")
                } else {
                    Some("|")
                }
            }
            _ => return None,
        };
        // After a failed directory change, a later independent or fallback
        // command can still run in the original directory. In that case
        // treat the whole source as unresolved.
        if command.changes_directory(dialect) {
            if dependency || matches!(next, Some("|" | "||")) {
                return None;
            }
            changed_directory = true;
        }
        if changed_directory && (next == Some("||") || (next.is_none() && input.peek().is_some())) {
            return None;
        }
        dependency = next.is_some();
        commands.push(command);
    }
    (!dependency && !commands.is_empty()).then_some(commands)
}
