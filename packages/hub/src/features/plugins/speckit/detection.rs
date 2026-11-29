//! Conservative static interface hints; discovery never executes project code.

pub(super) fn explicit_context(text: &str, path: &str) -> bool {
    let extension = std::path::Path::new(path)
        .extension()
        .and_then(std::ffi::OsStr::to_str);
    if extension == Some("py") {
        return [
            "SPECIFY_INIT_DIR",
            "SPECIFY_FEATURE_DIRECTORY",
            "SPECIFY_FEATURE_NO_PERSIST",
        ]
        .iter()
        .all(|name| python_read(text, name));
    }
    let mut block = None;
    let mut heredoc: Option<String> = None;
    let code = text
        .lines()
        .filter_map(|line| {
            let trimmed = line.trim_start();
            if let Some(end) = &heredoc {
                if trimmed == end {
                    heredoc = None;
                }
                return None;
            }
            if extension == Some("sh") {
                heredoc = quoted_heredoc(line);
            }
            if let Some(end) = block {
                if line.contains(end) {
                    block = None;
                }
                return None;
            }
            if extension == Some("ps1")
                && let Some(rest) = trimmed.strip_prefix("<#")
            {
                if !rest.contains("#>") {
                    block = Some("#>");
                }
                return None;
            }
            Some(uncomment(line, true))
        })
        .collect::<Vec<_>>()
        .join("\n");
    [
        "SPECIFY_INIT_DIR",
        "SPECIFY_FEATURE_DIRECTORY",
        "SPECIFY_FEATURE_NO_PERSIST",
    ]
    .iter()
    .all(|name| {
        if extension == Some("sh") {
            token(&code, &format!("${name}")) || token(&code, &format!("${{{name}"))
        } else {
            extension == Some("ps1")
                && token(
                    &code.to_ascii_lowercase(),
                    &format!("$env:{}", name.to_ascii_lowercase()),
                )
        }
    })
}

/// Only literal-delimited heredocs suppress expansion; unquoted ones read env.
fn quoted_heredoc(line: &str) -> Option<String> {
    let bytes = line.as_bytes();
    let mut index = 0;
    while index < bytes.len() {
        if matches!(bytes[index], b'\'' | b'"') {
            index = string_end(bytes, index, false);
        } else if bytes[index] == b'#' {
            break;
        } else if bytes[index..].starts_with(b"<<") {
            index += 2;
            if bytes.get(index) == Some(&b'-') {
                index += 1;
            }
            while bytes.get(index).is_some_and(u8::is_ascii_whitespace) {
                index += 1;
            }
            if bytes
                .get(index)
                .is_some_and(|quote| matches!(quote, b'\'' | b'"'))
            {
                let end = string_end(bytes, index, false);
                return line.get(index + 1..end.checked_sub(1)?).map(str::to_owned);
            }
        } else {
            index += 1;
        }
    }
    None
}

fn python_read(text: &str, name: &str) -> bool {
    let bytes = text.as_bytes();
    let mut index = 0;
    while index < bytes.len() {
        match bytes[index] {
            b'\'' | b'"' => {
                index = string_end(bytes, index, true);
                continue;
            }
            b'#' => {
                while bytes.get(index).is_some_and(|b| *b != b'\n') {
                    index += 1;
                }
                continue;
            }
            _ => {}
        }
        if index == 0 || !(bytes[index - 1].is_ascii_alphanumeric() || bytes[index - 1] == b'_') {
            for (prefix, opener) in [
                (b"environ".as_slice(), b'['),
                (b"environ.get".as_slice(), b'('),
                (b"getenv".as_slice(), b'('),
            ] {
                if !bytes[index..].starts_with(prefix) {
                    continue;
                }
                let mut at = index + prefix.len();
                while bytes.get(at).is_some_and(u8::is_ascii_whitespace) {
                    at += 1;
                }
                if bytes.get(at) != Some(&opener) {
                    continue;
                }
                at += 1;
                while bytes.get(at).is_some_and(u8::is_ascii_whitespace) {
                    at += 1;
                }
                if let Some(quote @ (b'\'' | b'"')) = bytes.get(at) {
                    let end = at + 1 + name.len();
                    if bytes.get(at + 1..end) == Some(name.as_bytes())
                        && bytes.get(end) == Some(quote)
                    {
                        return true;
                    }
                }
            }
        }
        index += 1;
    }
    false
}

fn string_end(bytes: &[u8], start: usize, triples: bool) -> usize {
    let quote = bytes[start];
    let width = if triples && bytes.get(start..start + 3) == Some(&[quote; 3]) {
        3
    } else {
        1
    };
    let mut at = start + width;
    while at < bytes.len() {
        if bytes[at] == b'\\' {
            at += 2;
        } else if bytes
            .get(at..at + width)
            .is_some_and(|end| end.iter().all(|b| *b == quote))
        {
            return at + width;
        } else {
            at += 1;
        }
    }
    bytes.len()
}

fn token(code: &str, token: &str) -> bool {
    code.match_indices(token).any(|(index, _)| {
        code[index + token.len()..]
            .chars()
            .next()
            .is_none_or(|next| !next.is_ascii_alphanumeric() && next != '_')
    })
}

fn uncomment(line: &str, mask_literals: bool) -> String {
    let mut quote = None;
    let mut escaped = false;
    let mut code = String::new();
    for character in line.chars() {
        if escaped {
            escaped = false;
            code.push(character);
            continue;
        }
        if character == '\\' && quote != Some('\'') {
            escaped = true;
            code.push(character);
            continue;
        }
        if Some(character) == quote {
            quote = None;
            code.push(if mask_literals && character == '\'' {
                ' '
            } else {
                character
            });
        } else if quote.is_none() {
            if character == '#' {
                break;
            }
            if matches!(character, '\'' | '"') {
                quote = Some(character);
            }
            if !(mask_literals && character == '\'') {
                code.push(character);
            }
        } else if !(mask_literals && quote == Some('\'')) {
            code.push(character);
        }
    }
    code
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn explicit_context_hints_ignore_python_literals_and_quoted_bash_heredocs() {
        let python = "os.getenv('SPECIFY_INIT_DIR'); os.getenv('SPECIFY_FEATURE_DIRECTORY'); os.getenv('SPECIFY_FEATURE_NO_PERSIST')";
        assert!(explicit_context(python, "common.py"));
        assert!(!explicit_context(
            &format!("example = \"{python}\""),
            "common.py"
        ));
        assert!(!explicit_context(
            &format!("example = \"\"\"\n{python}\n\"\"\""),
            "common.py"
        ));
        let bash = "$SPECIFY_INIT_DIR $SPECIFY_FEATURE_DIRECTORY $SPECIFY_FEATURE_NO_PERSIST";
        assert!(!explicit_context(
            &format!("cat <<'EOF'\n{bash}\nEOF\n"),
            "common.sh"
        ));
        assert!(explicit_context(
            &format!("cat <<EOF\n{bash}\nEOF\n"),
            "common.sh"
        ));
    }

    #[test]
    fn explicit_context_hints_require_variable_reads_outside_line_comments() {
        let names = "SPECIFY_INIT_DIR SPECIFY_FEATURE_DIRECTORY SPECIFY_FEATURE_NO_PERSIST";
        for path in ["common.sh", "common.py", "common.ps1"] {
            assert!(!explicit_context(&format!("# {names}"), path));
            assert!(!explicit_context(
                &format!("echo placeholder # {names}"),
                path
            ));
            assert!(!explicit_context(&format!("'{names}'"), path));
        }
        for (path, code) in [
            (
                "common.sh",
                "root=${SPECIFY_INIT_DIR:-}; feature=$SPECIFY_FEATURE_DIRECTORY; flag=${SPECIFY_FEATURE_NO_PERSIST:-0}",
            ),
            (
                "common.py",
                "root = os.environ.get('SPECIFY_INIT_DIR'); feature = os.environ['SPECIFY_FEATURE_DIRECTORY']; flag = os.getenv(\"SPECIFY_FEATURE_NO_PERSIST\")",
            ),
            (
                "common.ps1",
                "$root=$env:SPECIFY_INIT_DIR; $feature=$env:SPECIFY_FEATURE_DIRECTORY; $flag=$env:SPECIFY_FEATURE_NO_PERSIST",
            ),
        ] {
            assert!(explicit_context(code, path), "{path}");
            assert!(!explicit_context(&format!("# {code}"), path));
            let extension = std::path::Path::new(path)
                .extension()
                .and_then(std::ffi::OsStr::to_str);
            if extension == Some("ps1") {
                assert!(!explicit_context(&format!("<#\n{code}\n#>"), path));
                assert!(!explicit_context(&format!("'{code}'"), path));
            } else if extension == Some("sh") {
                assert!(!explicit_context(&format!("'{code}'"), path));
            } else {
                assert!(!explicit_context(&format!("\"\"\"\n{code}\n\"\"\""), path));
            }
            assert!(!explicit_context(
                &code.replace("SPECIFY_INIT_DIR", "SPECIFY_INIT_DIRECTORY"),
                path
            ));
        }
    }
}
