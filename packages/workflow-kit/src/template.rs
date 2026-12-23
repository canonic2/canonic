//! Lexical scopes and value-preserving templates. No second expansion pass.
use crate::expression::Expr;
use serde_json::{Map, Value};
use std::collections::{BTreeMap, BTreeSet};
use std::sync::Arc;

pub(crate) const MAX_DATA: usize = 16 * 1024 * 1024;

pub(crate) fn cost(value: &Value) -> Result<usize, String> {
    let mut left = MAX_DATA;
    charge(&mut left, value, 0)?;
    Ok(MAX_DATA - left)
}

pub(crate) fn check_inputs(fields: &Map<String, Value>) -> Result<(), String> {
    let mut left = MAX_DATA;
    charge_fields(&mut left, fields, 0)
}

fn charge_fields(
    left: &mut usize,
    fields: &Map<String, Value>,
    depth: usize,
) -> Result<(), String> {
    let mut bytes = 32;
    for (key, item) in fields {
        bytes += key.len() + 64;
        charge(left, item, depth + 1)?;
    }
    *left = left.checked_sub(bytes).ok_or("data limit exceeded")?;
    Ok(())
}

fn charge(left: &mut usize, value: &Value, depth: usize) -> Result<(), String> {
    if depth > 64 {
        return Err("data is nested more than 64 levels".into());
    }
    let mut bytes = 32;
    match value {
        Value::String(text) => bytes += text.len(),
        Value::Array(values) => {
            for item in values {
                charge(left, item, depth + 1)?;
            }
        }
        Value::Object(fields) => return charge_fields(left, fields, depth),
        _ => {}
    }
    *left = left.checked_sub(bytes).ok_or("data limit exceeded")?;
    Ok(())
}

pub(crate) fn identifier(name: &str) -> bool {
    name.len() <= 80
        && name.starts_with(|c: char| c.is_ascii_alphabetic() || c == '_')
        && name
            .bytes()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, b'_' | b'-'))
}

#[derive(Clone, Default)]
pub(crate) struct Names {
    pub(crate) inputs: BTreeSet<String>,
    pub(crate) results: BTreeSet<String>,
    pub(crate) locals: BTreeSet<String>,
}

impl Names {
    pub(crate) fn validate(&self, path: &[String]) -> Result<(), String> {
        match path[0].as_str() {
            "inputs" if path.len() == 1 || self.inputs.contains(&path[1]) => Ok(()),
            "steps" if path.len() > 2 && self.results.contains(&path[1]) => {
                if path[2] == "result"
                    || (path.len() == 3 && matches!(path[2].as_str(), "ok" | "error"))
                {
                    Ok(())
                } else {
                    Err("use steps.<id>.result, .ok or .error".into())
                }
            }
            "steps" => Err(format!(
                "unknown or forward step reference `{}`",
                path.join(".")
            )),
            "inputs" => Err(format!("undeclared input `{}`", path[1])),
            other if self.locals.contains(other) => Ok(()),
            other => Err(format!("unbound variable `{other}`")),
        }
    }
}

/// Values are immutable. Sibling branches share the outer values and store
/// their own step outputs privately.
#[derive(Clone, Default)]
pub(crate) struct Environment {
    pub(crate) inputs: Arc<Value>,
    pub(crate) results: BTreeMap<String, Arc<Value>>,
    pub(crate) locals: BTreeMap<String, Arc<Value>>,
}

impl Environment {
    pub(crate) fn lookup(&self, path: &[String]) -> Result<&Value, String> {
        let (root, more) = match path[0].as_str() {
            "inputs" => (Some(&self.inputs), &path[1..]),
            "steps" => (self.results.get(&path[1]), &path[2..]),
            local => (self.locals.get(local), &path[1..]),
        };
        let mut value = root.map(AsRef::as_ref);
        for name in more {
            value = match value {
                Some(Value::Array(items)) => name.parse::<usize>().ok().and_then(|i| items.get(i)),
                Some(Value::Object(fields)) => fields.get(name),
                _ => None,
            };
        }
        value.ok_or_else(|| format!("missing value `{}`", path.join(".")))
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum Template {
    Constant(Value),
    Expr(Expr),
    Text(Vec<Expr>),
    Array(Vec<Self>),
    Object(BTreeMap<String, Self>),
}

impl Template {
    pub(crate) fn string(value: Value, field: &str, names: &Names) -> Result<Self, String> {
        if !value.is_string() {
            return Err(format!("`{field}` needs text"));
        }
        Self::parse(value, names)
    }

    pub(crate) fn parse(value: Value, names: &Names) -> Result<Self, String> {
        match value {
            Value::String(text) if text.contains("${{") => Self::text(&text, names),
            Value::Array(items) => items
                .into_iter()
                .map(|v| Self::parse(v, names))
                .collect::<Result<_, _>>()
                .map(Self::Array),
            Value::Object(fields) => fields
                .into_iter()
                .map(|(k, v)| {
                    if k.contains("${{") {
                        return Err("field names must be literal".into());
                    }
                    Ok((k, Self::parse(v, names)?))
                })
                .collect::<Result<_, _>>()
                .map(Self::Object),
            other => Ok(Self::Constant(other)),
        }
    }

    fn text(mut rest: &str, names: &Names) -> Result<Self, String> {
        let mut parts = Vec::new();
        while let Some((prefix, expr)) = rest.split_once("${{") {
            if let Some(escaped) = prefix.strip_suffix('$') {
                parts.push(Expr::Literal(Value::String(format!("{escaped}${{{{"))));
                rest = expr;
                continue;
            }
            if !prefix.is_empty() {
                parts.push(Expr::Literal(Value::String(prefix.into())));
            }
            let (value, tail) = Expr::parse(expr, names)?;
            rest = tail.strip_prefix("}}").ok_or("unclosed expression")?;
            parts.push(value);
        }
        if !rest.is_empty() {
            parts.push(Expr::Literal(Value::String(rest.into())));
        }
        if parts.len() == 1 {
            return Ok(Self::Expr(parts.remove(0)));
        }
        Ok(Self::Text(parts))
    }

    /// Preserve the shape and every literal, including escaped delimiters.
    /// Array entries are distinct from the field holding the entire list.
    pub(crate) fn sample(
        &self,
        key: &str,
        item: bool,
        placeholder: &impl Fn(&str, bool) -> Value,
    ) -> Value {
        match self {
            Self::Array(items) => Value::Array(
                items
                    .iter()
                    .map(|item| item.sample(key, true, placeholder))
                    .collect(),
            ),
            Self::Object(fields) => Value::Object(
                fields
                    .iter()
                    .map(|(key, item)| (key.clone(), item.sample(key, false, placeholder)))
                    .collect(),
            ),
            Self::Constant(v) | Self::Expr(Expr::Literal(v)) => v.clone(),
            Self::Text(parts) if parts.iter().all(|p| matches!(p, Expr::Literal(_))) => self
                .eval(&Environment::default())
                .unwrap_or_else(|_| placeholder(key, item)),
            Self::Expr(_) | Self::Text(_) => placeholder(key, item),
        }
    }

    pub(crate) fn eval(&self, env: &Environment) -> Result<Value, String> {
        let mut left = MAX_DATA;
        self.render(env, &mut left)
    }

    fn render(&self, env: &Environment, left: &mut usize) -> Result<Value, String> {
        let value = match self {
            Self::Constant(v) => v.clone(),
            Self::Expr(expr) => expr.eval(env)?,
            Self::Text(parts) => {
                let mut text = String::new();
                for part in parts {
                    match part.eval(env)? {
                        Value::String(s) => text.push_str(&s),
                        v @ (Value::Bool(_) | Value::Number(_)) => text.push_str(&v.to_string()),
                        _ => {
                            return Err(
                                "only strings, numbers and booleans can be embedded in text".into(),
                            );
                        }
                    }
                    if text.len() > *left {
                        return Err("expanded text exceeds the data limit".into());
                    }
                }
                Value::String(text)
            }
            Self::Array(items) => {
                return items
                    .iter()
                    .map(|t| t.render(env, left))
                    .collect::<Result<_, _>>()
                    .map(Value::Array);
            }
            Self::Object(fields) => {
                let mut out = Map::new();
                for (name, item) in fields {
                    out.insert(name.clone(), item.render(env, left)?);
                }
                return Ok(Value::Object(out));
            }
        };
        charge(left, &value, 0)?;
        Ok(value)
    }
}
