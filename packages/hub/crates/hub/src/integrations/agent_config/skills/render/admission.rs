//! Static AST admission covers inactive branches without evaluating them.

use super::{
    Budget, Directive, Element, Expr, Operation, Result, Skill, Template, TraversalOperator,
    failure, invalid, safe_path,
};

pub(super) fn template(
    template: &Template,
    skill: Option<&Skill>,
    budget: &mut Budget<'_>,
    depth: usize,
    file: &str,
) -> Result<()> {
    budget.step(depth)?;
    for element in template.elements() {
        budget.step(depth)?;
        match element {
            Element::Literal(_) => {}
            Element::Interpolation(v) => {
                if let Expr::Traversal(t) = &v.expr
                    && matches!(&t.expr,Expr::Variable(n) if n.as_str()=="arguments")
                {
                    let skill = skill.ok_or_else(|| failure(file))?;
                    let [TraversalOperator::GetAttr(name)] = t.operators.as_slice() else {
                        return Err(failure(file));
                    };
                    if skill.manifest.arguments.mode == super::super::model::ArgumentMode::Context
                        || (name.as_str() != "all"
                            && !skill
                                .manifest
                                .arguments
                                .items
                                .iter()
                                .any(|a| a.name == name.as_str()))
                    {
                        return Err(invalid(
                            file,
                            "arguments",
                            "undeclared argument or reference in context mode",
                        ));
                    }
                    continue;
                }
                if let Expr::FuncCall(call) = &v.expr
                    && call.name.name.as_str() == "include"
                {
                    if skill.is_none() || !call.name.namespace.is_empty() || call.expand_final {
                        return Err(failure(file));
                    }
                    let [Expr::String(path)] = call.args.as_slice() else {
                        return Err(failure(file));
                    };
                    safe_path(path)?;
                    if path.rsplit_once('.').is_none_or(|(_, ext)| ext != "tftpl") {
                        return Err(invalid(
                            file,
                            "include",
                            "include source must have .tftpl suffix",
                        ));
                    }
                    continue;
                }
                expression(&v.expr, budget, depth + 1, file)?;
            }
            Element::Directive(v) => match v.as_ref() {
                Directive::If(v) => {
                    expression(&v.cond_expr, budget, depth + 1, file)?;
                    self::template(&v.true_template, skill, budget, depth + 1, file)?;
                    if let Some(v) = &v.false_template {
                        self::template(v, skill, budget, depth + 1, file)?;
                    }
                }
                Directive::For(v) => {
                    names(v.key_var.as_ref(), &v.value_var, file)?;
                    expression(&v.collection_expr, budget, depth + 1, file)?;
                    self::template(&v.template, skill, budget, depth + 1, file)?;
                }
            },
        }
    }
    Ok(())
}

pub(super) fn names(
    key: Option<&hcl::Identifier>,
    name: &hcl::Identifier,
    file: &str,
) -> Result<()> {
    if key == Some(name)
        || std::iter::once(name).chain(key).any(|n| {
            ROOTS.contains(&n.as_str())
                || FUNCTIONS.contains(&n.as_str())
                || n.as_str() == "include"
        })
    {
        return Err(invalid(
            file,
            "binding",
            "loop binding shadows a reserved root, function or another binding",
        ));
    }
    Ok(())
}

pub(super) const ROOTS: &[&str] = &["values", "skill", "host", "project", "package", "arguments"];
const FUNCTIONS: &[&str] = &[
    "length",
    "join",
    "split",
    "lower",
    "upper",
    "trimspace",
    "replace",
    "contains",
    "sort",
    "keys",
    "jsonencode",
    "yamlencode",
];

pub(super) fn expression(
    expr: &Expr,
    budget: &mut Budget<'_>,
    depth: usize,
    file: &str,
) -> Result<()> {
    budget.step(depth)?;
    match expr {
        Expr::Variable(n) if n.as_str() == "arguments" => {
            return Err(invalid(
                file,
                "arguments",
                "runtime inputs require a complete interpolation",
            ));
        }
        Expr::Null | Expr::Bool(_) | Expr::Number(_) | Expr::String(_) | Expr::Variable(_) => {}
        Expr::Parenthesis(e) => expression(e, budget, depth + 1, file)?,
        Expr::Array(items) => {
            for e in items {
                expression(e, budget, depth + 1, file)?;
            }
        }
        Expr::Object(items) => {
            for (k, v) in items {
                if let hcl::ObjectKey::Expression(e) = k {
                    expression(e, budget, depth + 1, file)?;
                }
                expression(v, budget, depth + 1, file)?;
            }
        }
        Expr::Traversal(v) => {
            expression(&v.expr, budget, depth + 1, file)?;
            for op in &v.operators {
                if let TraversalOperator::Index(e) = op {
                    expression(e, budget, depth + 1, file)?;
                }
            }
        }
        Expr::Conditional(v) => {
            for e in [&v.cond_expr, &v.true_expr, &v.false_expr] {
                expression(e, budget, depth + 1, file)?;
            }
        }
        Expr::Operation(v) => match v.as_ref() {
            Operation::Unary(v) => expression(&v.expr, budget, depth + 1, file)?,
            Operation::Binary(v) => {
                expression(&v.lhs_expr, budget, depth + 1, file)?;
                expression(&v.rhs_expr, budget, depth + 1, file)?;
            }
        },
        Expr::TemplateExpr(e) => template(
            &Template::from_expr(e).map_err(|_| failure(file))?,
            None,
            budget,
            depth + 1,
            file,
        )?,
        Expr::FuncCall(call) => {
            if !call.name.namespace.is_empty() || !FUNCTIONS.contains(&call.name.name.as_str()) {
                return Err(invalid(
                    file,
                    "function",
                    &format!("unsupported function: {}", call.name.name),
                ));
            }
            for e in &call.args {
                expression(e, budget, depth + 1, file)?;
            }
        }
        Expr::ForExpr(v) => {
            names(v.key_var.as_ref(), &v.value_var, file)?;
            expression(&v.collection_expr, budget, depth + 1, file)?;
            expression(&v.value_expr, budget, depth + 1, file)?;
            for e in v.key_expr.iter().chain(v.cond_expr.iter()) {
                expression(e, budget, depth + 1, file)?;
            }
        }
        _ => return Err(failure(file)),
    }
    Ok(())
}
