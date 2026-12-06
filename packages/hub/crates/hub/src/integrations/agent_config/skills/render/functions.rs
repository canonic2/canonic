//! Version 1 pure template functions; no host, environment or file access.
use super::{Budget, Result, Value, failure, invalid, weight};

pub(super) fn call(
    name: &str,
    mut args: Vec<Value>,
    budget: &mut Budget<'_>,
    file: &str,
) -> Result<Value> {
    prepare(name, &mut args, budget)?;
    let text = |i: usize| {
        args.get(i)
            .and_then(Value::as_str)
            .ok_or_else(|| failure(file))
    };
    let v = match (name, args.len()) {
        ("lower", 1) => Value::String(text(0)?.to_lowercase()),
        ("upper", 1) => Value::String(text(0)?.to_uppercase()),
        ("trimspace", 1) => Value::String(text(0)?.trim().to_owned()),
        ("length", 1) => Value::from(match &args[0] {
            Value::String(v) => {
                unicode_segmentation::UnicodeSegmentation::graphemes(v.as_str(), true).count()
            }
            Value::Array(v) => v.len(),
            Value::Object(v) => v.len(),
            _ => return Err(failure(file)),
        }),
        ("split", 2) => split(text(0)?, text(1)?, budget)?,
        ("join", count) if count >= 2 => {
            let lists = args[1..]
                .iter()
                .map(|v| v.as_array().ok_or_else(|| failure(file)))
                .collect::<Result<Vec<_>>>()?;
            let strings = lists
                .iter()
                .flat_map(|v| v.iter())
                .map(|v| v.as_str().ok_or_else(|| failure(file)))
                .collect::<Result<Vec<_>>>()?;
            let size = strings
                .iter()
                .map(|v| v.len())
                .sum::<usize>()
                .saturating_add(text(0)?.len().saturating_mul(strings.len()));
            budget.charge(size)?;
            Value::String(strings.join(text(0)?))
        }
        ("replace", 3) => Value::String(replace(text(0)?, text(1)?, text(2)?, budget, file)?),
        ("contains", 2) => Value::Bool(
            args[0]
                .as_array()
                .ok_or_else(|| failure(file))?
                .contains(&args[1]),
        ),
        ("keys", 1) => {
            let mut keys: Vec<_> = args[0]
                .as_object()
                .ok_or_else(|| failure(file))?
                .keys()
                .cloned()
                .collect();
            keys.sort();
            Value::Array(keys.into_iter().map(Value::String).collect())
        }
        ("sort", 1) => {
            let mut items = args[0]
                .as_array()
                .ok_or_else(|| failure(file))?
                .iter()
                .map(|v| v.as_str().map(str::to_owned).ok_or_else(|| failure(file)))
                .collect::<Result<Vec<_>>>()?;
            items.sort();
            Value::Array(items.into_iter().map(Value::String).collect())
        }
        ("jsonencode", 1) => Value::String(
            serde_json::to_string(&args[0])
                .map_err(|_| failure(file))?
                .replace('<', "\\u003c")
                .replace('>', "\\u003e")
                .replace('&', "\\u0026")
                .replace('\u{2028}', "\\u2028")
                .replace('\u{2029}', "\\u2029"),
        ),
        ("yamlencode", 1) => {
            Value::String(serde_saphyr::to_string(&args[0]).map_err(|_| failure(file))?)
        }
        _ => {
            return Err(invalid(
                file,
                "function",
                &format!("unknown function or invalid signature: {name}"),
            ));
        }
    };
    budget.charge(weight(&v))?;
    Ok(v)
}

fn split(separator: &str, text: &str, budget: &mut Budget<'_>) -> Result<Value> {
    let count = if separator.is_empty() {
        text.chars().count()
    } else {
        text.matches(separator).count().saturating_add(1)
    };
    budget.charge(
        count
            .saturating_mul(2 * std::mem::size_of::<Value>())
            .saturating_add(text.len()),
    )?;
    let items: Vec<_> = if separator.is_empty() {
        text.chars().map(|v| v.to_string()).collect()
    } else {
        text.split(separator).map(str::to_owned).collect()
    };
    Ok(Value::Array(items.into_iter().map(Value::String).collect()))
}

fn prepare(name: &str, args: &mut [Value], budget: &mut Budget<'_>) -> Result<()> {
    // Terraform string parameters admit scalar number/bool conversion. This
    // never reparses strings or turns collections into textual interpolation.
    let string_positions: &[usize] = match name {
        "lower" | "upper" | "trimspace" | "join" => &[0],
        "split" => &[0, 1],
        "replace" => &[0, 1, 2],
        _ => &[],
    };
    for &index in string_positions {
        if let Some(v) = args.get_mut(index) {
            coerce(v, budget)?;
        }
    }
    if matches!(name, "join" | "sort") {
        let start = usize::from(name == "join");
        for v in args.iter_mut().skip(start) {
            if let Value::Array(items) = v {
                for v in items {
                    coerce(v, budget)?;
                }
            }
        }
    }
    let expansion = match name {
        "jsonencode" | "yamlencode" => 6,
        "lower" | "upper" => 3,
        "sort" | "keys" | "trimspace" => 1,
        _ => 0,
    };
    if expansion > 0
        && let Some(value) = args.first()
    {
        budget.charge(weight(value).saturating_mul(expansion))?;
    }
    Ok(())
}

fn coerce(value: &mut Value, budget: &mut Budget<'_>) -> Result<()> {
    if matches!(value, Value::Number(_) | Value::Bool(_)) {
        let text = value.to_string();
        budget.charge(text.len())?;
        *value = Value::String(text);
    }
    Ok(())
}

fn replace(
    text: &str,
    search: &str,
    replacement: &str,
    budget: &mut Budget<'_>,
    file: &str,
) -> Result<String> {
    if let Some(pattern) = search.strip_prefix('/').and_then(|v| v.strip_suffix('/')) {
        let regex = budget.regex(pattern, file)?;
        let mut result = String::new();
        let mut end = 0;
        for capture in regex.captures_iter(text) {
            budget.step(1)?;
            let matched = capture.get(0).expect("whole match");
            budget.charge(matched.start() - end)?;
            result.push_str(&text[end..matched.start()]);
            let mut expanded = String::new();
            // Bound capture expansion before allocating the intermediate string.
            budget.charge(expanded_size(replacement, &capture))?;
            capture.expand(replacement, &mut expanded);
            result.push_str(&expanded);
            end = matched.end();
        }
        budget.charge(text.len() - end)?;
        result.push_str(&text[end..]);
        Ok(result)
    } else {
        let count = text.matches(search).count();
        budget.charge(
            text.len()
                .saturating_add(count.saturating_mul(replacement.len())),
        )?;
        Ok(text.replace(search, replacement))
    }
}

fn expanded_size(replacement: &str, capture: &regex::Captures<'_>) -> usize {
    static REFERENCES: std::sync::LazyLock<regex::Regex> = std::sync::LazyLock::new(|| {
        regex::Regex::new(r"\$\$|\$\{([^}]*)\}|\$([A-Za-z0-9_]+)")
            .expect("capture replacement syntax")
    });
    let mut size = replacement.len();
    for reference in REFERENCES.captures_iter(replacement) {
        let token = reference.get(0).expect("whole reference");
        let bytes = if token.as_str() == "$$" {
            1
        } else {
            let name = reference
                .get(1)
                .or_else(|| reference.get(2))
                .expect("reference name")
                .as_str();
            name.parse::<usize>()
                .ok()
                .and_then(|index| capture.get(index))
                .or_else(|| capture.name(name))
                .map_or(0, |value| value.len())
        };
        size = size.saturating_sub(token.len()).saturating_add(bytes);
    }
    size
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::AtomicBool;

    #[test]
    fn ordinary_regex_replacement_charges_actual_capture_expansion() {
        let cancelled = AtomicBool::new(false);
        let mut budget = Budget::new(&cancelled);
        let text = "x".repeat(20_000);
        let replacement = "ordinary replacement".repeat(3);
        for _ in 0..2 {
            assert_eq!(
                replace(&text, "/x/", &replacement, &mut budget, "entry").unwrap(),
                replacement.repeat(20_000)
            );
        }
        let regex = regex::Regex::new("(?P<name>é+)(x)?").unwrap();
        let capture = regex.captures("éé").unwrap();
        for template in [
            "literal",
            "$name",
            "${name} $2 $$ $0 $missing ${} ${☃} $1_",
            "$$$1",
            "${oops",
            "$999999999999999999999999999999",
            "$",
            "é\n$$",
        ] {
            let mut expanded = String::new();
            capture.expand(template, &mut expanded);
            assert_eq!(
                expanded_size(template, &capture),
                expanded.len(),
                "{template}"
            );
        }
    }
}
