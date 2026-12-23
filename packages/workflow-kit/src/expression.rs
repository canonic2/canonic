//! Bounded expressions over JSON. No method calls, file lookup or host globals.

use crate::template::{Environment, Names};
use serde_json::Value;
use std::cmp::Ordering;

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum Expr {
    Literal(Value),
    Path(Vec<String>),
    Not(Box<Self>),
    Binary(Op, Box<Self>, Box<Self>),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Op {
    Or,
    And,
    Eq,
    Ne,
    Lt,
    Le,
    Gt,
    Ge,
}

impl Expr {
    pub(crate) fn condition(raw: &str, names: &Names) -> Result<Self, String> {
        let raw = raw.trim();
        let text = match raw.strip_prefix("${{") {
            Some(body) => body.strip_suffix("}}").ok_or("unclosed expression")?,
            None => raw,
        };
        let (expr, tail) = Self::parse(text, names)?;
        if !tail.is_empty() {
            return Err("unexpected text after an expression".into());
        }
        Ok(expr)
    }

    // The parser consumes quoted strings and keys itself, so a delimiter
    // inside either one cannot accidentally close the surrounding template.
    pub(crate) fn parse<'a>(text: &'a str, names: &Names) -> Result<(Self, &'a str), String> {
        let mut parser = Parser {
            rest: text,
            names,
            remaining: 64,
        };
        let result = parser.expr(0, 0)?;
        let consumed = text.len() - parser.rest.trim_start().len();
        if consumed > 4096 {
            return Err("an expression exceeds 4096 bytes".into());
        }
        Ok((result, &text[consumed..]))
    }

    pub(crate) fn eval(&self, env: &Environment) -> Result<Value, String> {
        match self {
            Self::Literal(value) => Ok(value.clone()),
            Self::Path(path) => env.lookup(path).cloned(),
            Self::Not(value) => Ok(Value::Bool(!value.test(env)?)),
            Self::Binary(Op::Or, a, b) => Ok(Value::Bool(a.test(env)? || b.test(env)?)),
            Self::Binary(Op::And, a, b) => Ok(Value::Bool(a.test(env)? && b.test(env)?)),
            Self::Binary(op, a, b) => {
                let a = a.eval(env)?;
                let b = b.eval(env)?;
                let yes = match op {
                    Op::Eq => a == b,
                    Op::Ne => a != b,
                    Op::Lt => order(&a, &b)?.is_lt(),
                    Op::Le => order(&a, &b)?.is_le(),
                    Op::Gt => order(&a, &b)?.is_gt(),
                    Op::Ge => order(&a, &b)?.is_ge(),
                    Op::Or | Op::And => unreachable!(),
                };
                Ok(Value::Bool(yes))
            }
        }
    }

    pub(crate) fn test(&self, env: &Environment) -> Result<bool, String> {
        self.eval(env)?
            .as_bool()
            .ok_or_else(|| "a condition must be boolean".into())
    }
}

fn order(a: &Value, b: &Value) -> Result<Ordering, String> {
    if let (Some(a), Some(b)) = (a.as_str(), b.as_str()) {
        return Ok(a.cmp(b));
    }
    let integer = |v: &Value| {
        v.as_i64()
            .map(i128::from)
            .or_else(|| v.as_u64().map(i128::from))
    };
    if let (Some(a), Some(b)) = (integer(a), integer(b)) {
        return Ok(a.cmp(&b));
    }
    if [a, b]
        .iter()
        .any(|v| integer(v).is_some_and(|n| n.abs() > 9_007_199_254_740_991))
    {
        return Err("a large integer cannot be ordered against a decimal".into());
    }
    a.as_f64()
        .zip(b.as_f64())
        .and_then(|(a, b)| a.partial_cmp(&b))
        .ok_or_else(|| "order two numbers or two strings".into())
}

struct Parser<'a> {
    rest: &'a str,
    names: &'a Names,
    remaining: u8,
}

const OPS: [(&str, Op, u8); 8] = [
    ("||", Op::Or, 1),
    ("&&", Op::And, 2),
    ("==", Op::Eq, 3),
    ("!=", Op::Ne, 3),
    ("<=", Op::Le, 4),
    (">=", Op::Ge, 4),
    ("<", Op::Lt, 4),
    (">", Op::Gt, 4),
];

impl Parser<'_> {
    fn take(&mut self, token: &str) -> bool {
        if let Some(rest) = self.rest.trim_start().strip_prefix(token) {
            self.rest = rest;
            return true;
        }
        false
    }

    fn expr(&mut self, min: u8, depth: u8) -> Result<Expr, String> {
        if depth > 20 || self.remaining == 0 {
            return Err("expression is too complex".into());
        }
        self.remaining -= 1;
        let mut lhs = if self.take("!") {
            Expr::Not(Box::new(self.expr(5, depth + 1)?))
        } else if self.take("(") {
            let value = self.expr(0, depth + 1)?;
            if !self.take(")") {
                return Err("missing closing parenthesis".into());
            }
            value
        } else {
            self.atom()?
        };
        loop {
            self.rest = self.rest.trim_start();
            let Some((symbol, op, prec)) = OPS.iter().find(|(s, _, _)| self.rest.starts_with(s))
            else {
                break;
            };
            if *prec < min {
                break;
            }
            self.rest = &self.rest[symbol.len()..];
            let rhs = self.expr(prec + 1, depth + 1)?;
            lhs = Expr::Binary(*op, Box::new(lhs), Box::new(rhs));
        }
        Ok(lhs)
    }

    fn atom(&mut self) -> Result<Expr, String> {
        self.rest = self.rest.trim_start();
        if self.rest.starts_with(['"', '\'']) {
            return self.string().map(|s| Expr::Literal(Value::String(s)));
        }
        if self
            .rest
            .starts_with(|c: char| c.is_ascii_digit() || c == '-')
        {
            let length = self
                .rest
                .find(|c: char| !c.is_ascii_digit() && !".eE+-".contains(c))
                .unwrap_or(self.rest.len());
            let (num, rest) = self.rest.split_at(length);
            self.rest = rest;
            return serde_json::from_str(num)
                .map(Expr::Literal)
                .map_err(|_| "invalid number".into());
        }
        let first = self.word()?;
        match first.as_str() {
            "true" => return Ok(Expr::Literal(Value::Bool(true))),
            "false" => return Ok(Expr::Literal(Value::Bool(false))),
            "null" => return Ok(Expr::Literal(Value::Null)),
            _ => {}
        }
        let mut path = vec![first];
        while self.rest.starts_with(['.', '[']) {
            if self.take(".") {
                path.push(self.word()?);
            } else {
                self.take("[");
                self.rest = self.rest.trim_start();
                let key = if self.rest.starts_with(['"', '\'']) {
                    self.string()?
                } else {
                    self.word()?
                        .parse::<usize>()
                        .map_err(|_| "use a number or quoted key in brackets")?
                        .to_string()
                };
                path.push(key);
                if !self.take("]") {
                    return Err("missing closing bracket".into());
                }
            }
            if path.len() > 32 {
                return Err("reference is too deep".into());
            }
        }
        self.names.validate(&path)?;
        Ok(Expr::Path(path))
    }

    fn word(&mut self) -> Result<String, String> {
        let len = self
            .rest
            .find(|c: char| !c.is_ascii_alphanumeric() && !matches!(c, '_' | '-'))
            .unwrap_or(self.rest.len());
        if len == 0 {
            return Err("expected a reference or JSON literal".into());
        }
        let (name, rest) = self.rest.split_at(len);
        self.rest = rest;
        Ok(name.into())
    }

    fn string(&mut self) -> Result<String, String> {
        let quote = self.rest.as_bytes()[0] as char;
        let mut escaped = false;
        for (i, c) in self.rest.char_indices().skip(1) {
            if c == quote && !escaped {
                let (s, rest) = self.rest.split_at(i + 1);
                self.rest = rest;
                return if quote == '"' {
                    serde_json::from_str(s).map_err(|_| "invalid quoted string".into())
                } else {
                    Ok(s[1..i].replace("\\'", "'"))
                };
            }
            escaped = c == '\\' && !escaped;
        }
        Err("unclosed string".into())
    }
}
