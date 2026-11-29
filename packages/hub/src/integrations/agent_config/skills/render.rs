//! Bounded HCL AST orchestration: typed runtime references and includes remain
//! segments, while HCL evaluates ordinary value expressions. No source code runs.

use super::{Skill, invalid, safe_path};
use crate::integrations::agent_config::Result;
use hcl::{
    Expression as Expr, Template, Value,
    eval::{Context, Evaluate},
    expr::{Operation, TraversalOperator},
    template::{Directive, Element, Strip},
};
use std::{
    collections::BTreeMap,
    str::FromStr,
    sync::atomic::{AtomicBool, Ordering},
};
mod admission;
mod functions;

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum Segment {
    Text(String),
    Argument(String),
}

pub(crate) type Variables = BTreeMap<String, Value>;

fn weight(value: &Value) -> usize {
    match value {
        Value::String(v) => v.len().saturating_add(32),
        Value::Array(v) => v.iter().fold(32usize, |n, v| n.saturating_add(weight(v))),
        Value::Object(v) => v.iter().fold(32usize, |n, (k, v)| {
            n.saturating_add(k.len()).saturating_add(weight(v))
        }),
        _ => 32,
    }
}

pub(crate) struct Budget<'a> {
    steps: usize,
    bytes: usize,
    cancelled: &'a AtomicBool,
    regexes: std::collections::VecDeque<(String, regex::Regex)>,
}

impl<'a> Budget<'a> {
    pub(crate) fn new(cancelled: &'a AtomicBool) -> Self {
        Self {
            steps: 0,
            bytes: 0,
            cancelled,
            regexes: std::collections::VecDeque::new(),
        }
    }
    fn step(&mut self, depth: usize) -> Result<()> {
        self.steps += 1;
        if depth > 32 || self.steps > 100_000 || self.cancelled.load(Ordering::Relaxed) {
            return Err(invalid(
                "render",
                "capacity",
                "render cancelled or depth/work budget exceeded",
            ));
        }
        Ok(())
    }
    fn charge(&mut self, bytes: usize) -> Result<()> {
        self.bytes = self.bytes.saturating_add(bytes);
        if self.bytes > 128 * 1024 * 1024 {
            return Err(invalid(
                "render",
                "capacity",
                "render allocation budget exceeded",
            ));
        }
        Ok(())
    }

    fn regex(&mut self, pattern: &str, file: &str) -> Result<regex::Regex> {
        if let Some((_, regex)) = self.regexes.iter().find(|(key, _)| key == pattern) {
            return Ok(regex.clone());
        }
        self.step(0)?;
        self.charge(pattern.len())?;
        let regex = regex::RegexBuilder::new(pattern)
            .size_limit(1024 * 1024)
            .build()
            .map_err(|_| failure(file))?;
        if self.regexes.len() == 32 {
            self.regexes.pop_front();
        }
        self.regexes.push_back((pattern.to_owned(), regex.clone()));
        Ok(regex)
    }
}

pub(crate) fn value(value: &serde_json::Value) -> Value {
    serde_json::from_value(value.clone()).expect("JSON values are HCL values")
}

fn failure(file: &str) -> crate::integrations::agent_config::Error {
    invalid(
        file,
        "template",
        "invalid HCL expression, undefined reference or incompatible value; source values are omitted",
    )
}

pub(crate) fn condition(
    text: &str,
    vars: &Variables,
    budget: &mut Budget<'_>,
    file: &str,
) -> Result<bool> {
    let expr = Expr::from_str(text).map_err(|_| failure(file))?;
    admission::expression(&expr, budget, 0, file)?;
    boolean(&eval(&expr, vars, budget, 0, file)?, file)
}

fn boolean(v: &Value, file: &str) -> Result<bool> {
    v.as_bool().ok_or_else(|| failure(file))
}

fn pairs(v: Value, file: &str) -> Result<Vec<(Value, Value)>> {
    match v {
        Value::Array(items) => Ok(items
            .into_iter()
            .enumerate()
            .map(|(i, v)| (Value::from(i), v))
            .collect()),
        Value::Object(items) => {
            let mut items: Vec<_> = items.into_iter().collect();
            items.sort_by(|a, b| a.0.cmp(&b.0));
            Ok(items
                .into_iter()
                .map(|(k, v)| (Value::String(k), v))
                .collect())
        }
        _ => Err(failure(file)),
    }
}

fn bind(
    vars: &Variables,
    key: Option<&hcl::Identifier>,
    name: &hcl::Identifier,
    k: Value,
    v: Value,
    file: &str,
    budget: &mut Budget<'_>,
) -> Result<Variables> {
    admission::names(key, name, file)?;
    budget.charge(vars.values().map(weight).sum())?;
    let mut vars = vars.clone();
    if let Some(key) = key {
        vars.insert(key.to_string(), k);
    }
    vars.insert(name.to_string(), v);
    Ok(vars)
}

#[expect(
    clippy::too_many_lines,
    reason = "One exhaustive AST dispatch preserves HCL expression boundaries"
)]
fn eval(
    expr: &Expr,
    vars: &Variables,
    budget: &mut Budget<'_>,
    depth: usize,
    file: &str,
) -> Result<Value> {
    budget.step(depth)?;
    let prepared = match expr {
        Expr::Variable(name) => {
            let value = vars.get(name.as_str()).ok_or_else(|| failure(file))?;
            budget.charge(weight(value))?;
            return Ok(value.clone());
        }
        Expr::Parenthesis(v) => return eval(v, vars, budget, depth + 1, file),
        Expr::Conditional(v) => {
            let yes = boolean(&eval(&v.cond_expr, vars, budget, depth + 1, file)?, file)?;
            return eval(
                if yes { &v.true_expr } else { &v.false_expr },
                vars,
                budget,
                depth + 1,
                file,
            );
        }
        Expr::Traversal(v) => {
            let mut v = v.as_ref().clone();
            v.expr = eval(&v.expr, vars, budget, depth + 1, file)?.into();
            for op in &mut v.operators {
                if let TraversalOperator::Index(e) = op {
                    *e = eval(e, vars, budget, depth + 1, file)?.into();
                }
            }
            Expr::Traversal(Box::new(v))
        }
        Expr::Operation(v) => {
            let mut v = v.as_ref().clone();
            match &mut v {
                Operation::Unary(v) => {
                    v.expr = eval(&v.expr, vars, budget, depth + 1, file)?.into();
                }
                Operation::Binary(v) => {
                    v.lhs_expr = eval(&v.lhs_expr, vars, budget, depth + 1, file)?.into();
                    v.rhs_expr = eval(&v.rhs_expr, vars, budget, depth + 1, file)?.into();
                }
            }
            Expr::Operation(Box::new(v))
        }
        Expr::Array(items) => Expr::Array(
            items
                .iter()
                .map(|v| eval(v, vars, budget, depth + 1, file).map(Into::into))
                .collect::<Result<_>>()?,
        ),
        Expr::Object(items) => {
            let mut out = hcl::Object::new();
            for (key, v) in items {
                let key = match key {
                    hcl::expr::ObjectKey::Identifier(v) => {
                        hcl::expr::ObjectKey::Identifier(v.clone())
                    }
                    hcl::expr::ObjectKey::Expression(v) => hcl::expr::ObjectKey::Expression(
                        eval(v, vars, budget, depth + 1, file)?.into(),
                    ),
                    _ => return Err(failure(file)),
                };
                out.insert(key, eval(v, vars, budget, depth + 1, file)?.into());
            }
            Expr::Object(out)
        }
        Expr::FuncCall(call) => {
            if !call.name.namespace.is_empty() {
                return Err(failure(file));
            }
            let mut args = call
                .args
                .iter()
                .map(|v| eval(v, vars, budget, depth + 1, file))
                .collect::<Result<Vec<_>>>()?;
            if call.expand_final {
                let Some(Value::Array(items)) = args.pop() else {
                    return Err(failure(file));
                };
                budget.charge(items.len().saturating_mul(std::mem::size_of::<Value>()))?;
                args.extend(items);
            }
            return functions::call(call.name.name.as_str(), args, budget, file);
        }
        Expr::ForExpr(v) => {
            let items = pairs(
                eval(&v.collection_expr, vars, budget, depth + 1, file)?,
                file,
            )?;
            let mut array = Vec::new();
            let mut object = hcl::Map::new();
            for (k, item) in items {
                budget.step(depth + 1)?;
                let child = bind(
                    vars,
                    v.key_var.as_ref(),
                    &v.value_var,
                    k,
                    item,
                    file,
                    budget,
                )?;
                if let Some(cond) = &v.cond_expr
                    && !boolean(&eval(cond, &child, budget, depth + 1, file)?, file)?
                {
                    continue;
                }
                let value = eval(&v.value_expr, &child, budget, depth + 1, file)?;
                budget.charge(weight(&value))?;
                if let Some(key) = &v.key_expr {
                    let key = eval(key, &child, budget, depth + 1, file)?
                        .as_str()
                        .ok_or_else(|| failure(file))?
                        .to_owned();
                    if v.grouping {
                        let values = object
                            .entry(key)
                            .or_insert_with(|| Value::Array(Vec::new()));
                        let Value::Array(items) = values else {
                            return Err(failure(file));
                        };
                        items.push(value);
                    } else if object.insert(key, value).is_some() {
                        return Err(failure(file));
                    }
                } else {
                    array.push(value);
                }
            }
            return Ok(if v.key_expr.is_some() {
                Value::Object(object)
            } else {
                Value::Array(array)
            });
        }
        Expr::TemplateExpr(expr) => {
            let template = Template::from_expr(expr).map_err(|_| failure(file))?;
            let mut segments = Vec::new();
            walk(
                None,
                &template,
                vars,
                budget,
                &mut segments,
                &mut vec![file.to_owned()],
                depth + 1,
                Strip::None,
                Strip::None,
            )?;
            let text = segments
                .into_iter()
                .map(|v| match v {
                    Segment::Text(v) => Ok(v),
                    Segment::Argument(_) => Err(failure(file)),
                })
                .collect::<Result<String>>()?;
            return Ok(Value::String(text));
        }
        Expr::Null | Expr::Bool(_) | Expr::Number(_) | Expr::String(_) => expr.clone(),
        _ => return Err(failure(file)),
    };
    let v = prepared
        .evaluate(&Context::new())
        .map_err(|_| failure(file))?;
    budget.charge(weight(&v))?;
    Ok(v)
}

fn strip(element: &Element) -> Strip {
    match element {
        Element::Literal(_) => Strip::None,
        Element::Interpolation(v) => v.strip,
        Element::Directive(v) => match v.as_ref() {
            Directive::If(v) => Strip::from((v.if_strip.strip_start(), v.endif_strip.strip_end())),
            Directive::For(v) => {
                Strip::from((v.for_strip.strip_start(), v.endfor_strip.strip_end()))
            }
        },
    }
}

#[cfg(test)]
pub(crate) fn render(
    skill: &Skill,
    text: &str,
    vars: &Variables,
    budget: &mut Budget<'_>,
    file: &str,
) -> Result<Vec<Segment>> {
    let template = parse(skill, text, budget, file)?;
    render_parsed(skill, &template, vars, budget, file)
}

pub(crate) fn render_parsed(
    skill: &Skill,
    template: &Template,
    vars: &Variables,
    budget: &mut Budget<'_>,
    file: &str,
) -> Result<Vec<Segment>> {
    let mut output = Vec::new();
    walk(
        Some(skill),
        template,
        vars,
        budget,
        &mut output,
        &mut vec![file.to_owned()],
        0,
        Strip::None,
        Strip::None,
    )?;
    let bytes: usize = output
        .iter()
        .map(|v| match v {
            Segment::Text(v) | Segment::Argument(v) => v.len(),
        })
        .sum();
    if bytes > super::capture::FILE_LIMIT {
        return Err(invalid(file, "capacity", "rendered file exceeds 16 MiB"));
    }
    Ok(output)
}

pub(crate) fn parse(
    skill: &Skill,
    text: &str,
    budget: &mut Budget<'_>,
    file: &str,
) -> Result<Template> {
    let template = Template::from_str(text).map_err(|_| failure(file))?;
    admission::template(&template, Some(skill), budget, 0, file)?;
    Ok(template)
}

#[expect(
    clippy::too_many_arguments,
    reason = "The render frame carries lexical context, limits, provenance and HCL whitespace boundaries"
)]
fn walk(
    skill: Option<&Skill>,
    template: &Template,
    vars: &Variables,
    budget: &mut Budget<'_>,
    output: &mut Vec<Segment>,
    stack: &mut Vec<String>,
    depth: usize,
    prev: Strip,
    next: Strip,
) -> Result<()> {
    budget.step(depth)?;
    let file = stack.last().expect("entry provenance").clone();
    let elements = template.elements();
    for (i, element) in elements.iter().enumerate() {
        budget.step(depth)?;
        match element {
            Element::Literal(v) => {
                let start = if i == 0 {
                    prev
                } else {
                    strip(&elements[i - 1])
                };
                let end = if i + 1 == elements.len() {
                    next
                } else {
                    strip(&elements[i + 1])
                };
                let v = if start.strip_end() {
                    v.trim_start_matches(char::is_whitespace)
                } else {
                    v.as_str()
                };
                let v = if end.strip_start() {
                    v.trim_end_matches(char::is_whitespace)
                } else {
                    v
                };
                budget.charge(v.len())?;
                output.push(Segment::Text(v.to_owned()));
            }
            Element::Interpolation(v) => {
                interpolation(skill, &v.expr, vars, budget, output, stack, depth)?;
            }
            Element::Directive(v) => match v.as_ref() {
                Directive::If(v) => {
                    if boolean(&eval(&v.cond_expr, vars, budget, depth + 1, &file)?, &file)? {
                        walk(
                            skill,
                            &v.true_template,
                            vars,
                            budget,
                            output,
                            stack,
                            depth + 1,
                            v.if_strip,
                            if v.false_template.is_some() {
                                v.else_strip
                            } else {
                                v.endif_strip
                            },
                        )?;
                    } else if let Some(t) = &v.false_template {
                        walk(
                            skill,
                            t,
                            vars,
                            budget,
                            output,
                            stack,
                            depth + 1,
                            v.else_strip,
                            v.endif_strip,
                        )?;
                    }
                }
                Directive::For(v) => {
                    for (k, item) in pairs(
                        eval(&v.collection_expr, vars, budget, depth + 1, &file)?,
                        &file,
                    )? {
                        let child = bind(
                            vars,
                            v.key_var.as_ref(),
                            &v.value_var,
                            k,
                            item,
                            &file,
                            budget,
                        )?;
                        walk(
                            skill,
                            &v.template,
                            &child,
                            budget,
                            output,
                            stack,
                            depth + 1,
                            v.for_strip,
                            v.endfor_strip,
                        )?;
                    }
                }
            },
        }
    }
    Ok(())
}

fn interpolation(
    skill: Option<&Skill>,
    expr: &Expr,
    vars: &Variables,
    budget: &mut Budget<'_>,
    output: &mut Vec<Segment>,
    stack: &mut Vec<String>,
    depth: usize,
) -> Result<()> {
    let file = stack.last().expect("entry provenance").clone();
    if let Expr::Traversal(t) = expr
        && matches!(&t.expr,Expr::Variable(n) if n.as_str()=="arguments")
    {
        let skill = skill.ok_or_else(|| failure(&file))?;
        let [TraversalOperator::GetAttr(name)] = t.operators.as_slice() else {
            return Err(failure(&file));
        };
        let name = name.as_str();
        if name != "all"
            && !skill
                .manifest
                .arguments
                .items
                .iter()
                .any(|a| a.name == name)
        {
            return Err(invalid(&file, "arguments", "undeclared argument"));
        }
        output.push(Segment::Argument(name.into()));
        return Ok(());
    }
    if let Expr::FuncCall(call) = expr
        && call.name.name.as_str() == "include"
    {
        let source_skill = skill.ok_or_else(|| failure(&file))?;
        if !call.name.namespace.is_empty() || call.expand_final {
            return Err(failure(&file));
        }
        let [Expr::String(path)] = call.args.as_slice() else {
            return Err(failure(&file));
        };
        safe_path(path)?;
        if path.rsplit_once('.').is_none_or(|(_, ext)| ext != "tftpl") || stack.contains(path) {
            return Err(invalid(
                &file,
                "include",
                "unsafe fragment or include cycle",
            ));
        }
        let source = source_skill
            .bundle
            .files
            .get(path)
            .ok_or_else(|| invalid(&file, "include", "fragment is missing"))?;
        let source = std::str::from_utf8(&source.bytes).map_err(|_| failure(path))?;
        let fragment = Template::from_str(source).map_err(|_| failure(path))?;
        admission::template(&fragment, Some(source_skill), budget, depth + 1, path)?;
        stack.push(path.clone());
        walk(
            skill,
            &fragment,
            vars,
            budget,
            output,
            stack,
            depth + 1,
            Strip::None,
            Strip::None,
        )?;
        stack.pop();
        return Ok(());
    }
    let value = eval(expr, vars, budget, depth + 1, &file)?;
    let text = match value {
        Value::String(v) => v,
        Value::Number(v) => v.to_string(),
        Value::Bool(v) => v.to_string(),
        _ => return Err(failure(&file)),
    };
    budget.charge(text.len())?;
    output.push(Segment::Text(text));
    Ok(())
}
