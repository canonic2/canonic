//! Compile each block in lexical order. Validate unchosen branches too.
use super::{Error, Inputs, Resources, Steps, Type, present};
use crate::action::{Effect, literal};
use crate::contract::Contract;
use crate::expression::Expr;
use crate::template::{Names, Template, identifier};
use serde::Deserialize;
use serde_json::{Map, Value};
use std::collections::{BTreeMap, BTreeSet};
use std::sync::Arc;

#[derive(Deserialize)]
pub(super) struct Raw {
    #[serde(default, rename = "then", deserialize_with = "present")]
    yes: Option<Steps>,
    #[serde(default, rename = "else", deserialize_with = "present")]
    no: Option<Steps>,
    #[serde(default, rename = "do", deserialize_with = "present")]
    body: Option<Steps>,
    #[serde(default, deserialize_with = "present")]
    parallel: Option<Vec<Steps>>,
    #[serde(flatten)]
    fields: Map<String, Value>,
}

#[derive(Debug)]
pub(crate) struct Block {
    pub(crate) steps: Vec<Step>,
    pub(crate) outputs: Option<Template>,
}

#[derive(Debug)]
pub(crate) struct Step {
    pub(crate) id: String,
    pub(crate) line: usize,
    pub(crate) description: String,
    /// The result check from `returns` or `output`.
    pub(crate) output: Option<Arc<Contract>>,
    pub(crate) kind: Kind,
}

#[derive(Debug)]
pub(crate) enum Kind {
    Set(Template),
    Assert(Expr),
    If(Expr, Arc<Block>, Option<Arc<Block>>),
    Each(Template, Box<Iteration>),
    Repeat(Box<Repeat>),
    Parallel(Vec<Arc<Block>>),
    Call(String, Template),
    Wait(u64),
    Action(Box<ActionStep>),
}

#[derive(Debug)]
pub(crate) struct Iteration {
    pub(crate) name: String,
    pub(crate) body: Arc<Block>,
    pub(crate) concurrency: usize,
    pub(crate) skip: Option<Expr>,
    pub(crate) stop: Option<Expr>,
}

#[derive(Debug)]
pub(crate) struct Repeat {
    pub(crate) name: String,
    pub(crate) body: Arc<Block>,
    pub(crate) limit: u64,
    pub(crate) initial: Template,
    pub(crate) before: Option<Expr>,
    pub(crate) after: Option<Expr>,
}

#[derive(Debug)]
pub(crate) struct ActionStep {
    pub(crate) effect: Effect,
    pub(crate) retry: Retry,
    pub(crate) timeout_ms: u64,
    pub(crate) continue_on_error: bool,
}

impl ActionStep {
    fn new(effect: Effect, key: &str, fields: &mut Map<String, Value>) -> Result<Self, String> {
        if key == "approve" && (fields.contains_key("timeout_ms") || fields.contains_key("retry")) {
            return Err("an approval has no timeout or retry policy".into());
        }
        let timeout_ms = match fields.remove("timeout_ms") {
            None => 60_000,
            Some(v) => v
                .as_u64()
                .filter(|n| (1..=86_400_000).contains(n))
                .ok_or("invalid timeout_ms")?,
        };
        let retry = retry(fields.remove("retry"))?;
        let continue_on_error = match fields.remove("on_error") {
            None => false,
            Some(v) => match v.as_str() {
                Some("fail") => false,
                Some("continue") if !matches!(key, "approve" | "review" | "snapshot") => true,
                _ => return Err("invalid on_error for this action".into()),
            },
        };
        Ok(Self {
            effect,
            retry,
            timeout_ms,
            continue_on_error,
        })
    }
}

impl Step {
    pub(crate) fn action(&self) -> &ActionStep {
        let Kind::Action(action) = &self.kind else {
            unreachable!("only an action dispatches and accepts a reply")
        };
        action
    }
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Retry {
    pub(crate) attempts: u32,
    #[serde(default)]
    pub(crate) delay_ms: u64,
    #[serde(default = "one")]
    pub(crate) backoff: u32,
}
fn one() -> u32 {
    1
}

fn retry(value: Option<Value>) -> Result<Retry, String> {
    let Some(value) = value else {
        return Ok(Retry {
            attempts: 1,
            delay_ms: 0,
            backoff: 1,
        });
    };
    let policy: Retry = serde_json::from_value(value).map_err(|_| "invalid retry settings")?;
    if !(1..=10).contains(&policy.attempts)
        || policy.delay_ms > 3_600_000
        || !(1..=10).contains(&policy.backoff)
    {
        return Err("expected 1..10 attempts, 0..3600000 delay_ms and 1..10 backoff".into());
    }
    Ok(policy)
}

fn condition(value: Value, names: &Names) -> Result<Expr, String> {
    match value {
        Value::String(s) => Expr::condition(&s, names),
        Value::Bool(_) => Ok(Expr::Literal(value)),
        _ => Err("expected a boolean or condition".into()),
    }
}

fn take(fields: &mut Map<String, Value>, name: &str) -> Result<String, String> {
    literal(
        fields
            .remove(name)
            .ok_or_else(|| format!("a step needs `{name}`"))?,
        name,
    )
}

fn contract(fields: &mut Map<String, Value>) -> Result<Option<Contract>, String> {
    match (fields.remove("returns"), fields.remove("output")) {
        (None, None) => Ok(None),
        (None, Some(schema)) => Contract::parse(schema).map(Some),
        (Some(kind), None) => serde_json::from_value::<Type>(kind)
            .map(|kind| Some(kind.into()))
            .map_err(|_| "invalid result type".into()),
        (Some(_), Some(_)) => Err("use either `returns` or `output`".into()),
    }
}

const ACTIONS: &[&str] = &[
    "set",
    "assert",
    "if",
    "for_each",
    "repeat",
    "call",
    "wait_ms",
    "run",
    "node",
    "python",
    "shell",
    "mcp_start",
    "mcp",
    "mcp_request",
    "http",
    "openapi",
    "graphql",
    "json_rpc",
    "desktop",
    "browser",
    "device",
    "terminal",
    "agent",
    "approve",
    "review",
    "snapshot",
    "file",
];

// While building one step, errors either belong to the current line or
// carry a more precise source location from a nested block.
enum Issue {
    Here(String),
    Child(Error),
}

impl From<String> for Issue {
    fn from(message: String) -> Self {
        Self::Here(message)
    }
}

impl From<&str> for Issue {
    fn from(message: &str) -> Self {
        Self::Here(message.into())
    }
}

impl Issue {
    fn at(self, line: usize) -> Error {
        match self {
            Self::Here(message) => Error::at(line, message),
            Self::Child(error) => error,
        }
    }
}

pub(super) struct Compiler<'a, 'b> {
    pub(super) resources: &'a mut Resources<'b>,
    pub(super) signatures: &'a BTreeMap<String, Inputs>,
    pub(super) calls: &'a mut BTreeSet<String>,
}

impl Compiler<'_, '_> {
    pub(super) fn block(
        &mut self,
        raw: Steps,
        outputs: Option<Value>,
        mut names: Names,
        depth: u8,
    ) -> Result<Arc<Block>, Error> {
        if depth > 12 || raw.is_empty() || raw.len() > 1024 {
            return Err(Error::document(
                "expected 1..1024 steps and at most 12 nested blocks",
            ));
        }
        let mut steps = Vec::with_capacity(raw.len());
        let mut last = 1;
        for item in raw {
            last = usize::try_from(item.referenced.line())
                .map_err(|_| Error::document("source line exceeds platform limits"))?;
            let step = self
                .compile(item.value, &names, depth, last)
                .map_err(|e| e.at(last))?;
            if !names.results.insert(step.id.clone()) {
                return Err(Error::at(last, format!("duplicate step `{}`", step.id)));
            }
            steps.push(step);
        }
        let outputs = outputs
            .map(|v| Template::parse(v, &names))
            .transpose()
            .map_err(|e| Error::at(last, e))?;
        Ok(Arc::new(Block { steps, outputs }))
    }

    fn compile(
        &mut self,
        mut raw: Raw,
        names: &Names,
        depth: u8,
        line: usize,
    ) -> Result<Step, Issue> {
        let f = &mut raw.fields;
        let id = take(f, "id")?;
        if !identifier(&id) {
            return Err("invalid step id".into());
        }
        let description = f
            .remove("description")
            .map(|v| {
                v.as_str()
                    .map(str::to_owned)
                    .ok_or("expected a description")
            })
            .transpose()?
            .unwrap_or_default();
        let output = contract(f)?.map(Arc::new);
        let keys: Vec<_> = ACTIONS
            .iter()
            .copied()
            .filter(|key| f.contains_key(*key))
            .collect();
        let kind = match (keys.as_slice(), raw.parallel.take()) {
            ([], Some(branches)) => {
                if !(2..=32).contains(&branches.len()) {
                    return Err("parallel expects 2..32 branches".into());
                }
                let blocks = branches
                    .into_iter()
                    .map(|steps| self.child(steps, names.clone(), depth))
                    .collect::<Result<_, _>>()?;
                Kind::Parallel(blocks)
            }
            ([key], None) => {
                let value = f.remove(*key).ok_or("missing step value")?;
                self.kind(key, value, &mut raw, names, depth)?
            }
            _ => return Err("each step needs exactly one action".into()),
        };
        if let Kind::Action(action) = &kind
            && let Some(target) = action.effect.target()
        {
            self.resources.targets.push((line, target));
        }
        if raw.yes.is_some() || raw.no.is_some() || raw.body.is_some() {
            return Err("unexpected then, else or do block".into());
        }
        let fields = &mut raw.fields;
        if let Some(key) = fields.keys().next() {
            return Err(format!("unexpected field `{key}` in `{id}`").into());
        }
        Ok(Step {
            id,
            line,
            description,
            output,
            kind,
        })
    }

    fn child(&mut self, steps: Steps, names: Names, depth: u8) -> Result<Arc<Block>, Issue> {
        self.block(steps, None, names, depth + 1)
            .map_err(Issue::Child)
    }

    fn iteration(
        &mut self,
        key: &str,
        value: Value,
        raw: &mut Raw,
        names: &Names,
        depth: u8,
    ) -> Result<Kind, Issue> {
        let fields = &mut raw.fields;
        let var = take(fields, "as")?;
        if !identifier(&var)
            || matches!(var.as_str(), "inputs" | "steps" | "true" | "false" | "null")
            || names.locals.contains(&var)
        {
            return Err("invalid or shadowed loop variable".into());
        }
        let mut inner = names.clone();
        inner.locals.insert(var.clone());
        let body = self.child(
            raw.body.take().ok_or("loop needs do")?,
            inner.clone(),
            depth,
        )?;
        let mut test = |k: &str| fields.remove(k).map(|v| condition(v, &inner)).transpose();
        if key == "repeat" {
            let before = test("while")?;
            let after = test("until")?;
            let limit = value
                .as_u64()
                .filter(|n| (1..=10_000).contains(n))
                .ok_or("repeat expects 1..10000")?;
            let initial = Template::parse(fields.remove("initial").unwrap_or_default(), names)?;
            return Ok(Kind::Repeat(Box::new(Repeat {
                name: var,
                body,
                limit,
                initial,
                before,
                after,
            })));
        }
        let skip = test("continue_if")?;
        let stop = test("break_if")?;
        let concurrency = match fields.remove("concurrency") {
            None => 1,
            Some(v) => v
                .as_u64()
                .and_then(|n| usize::try_from(n).ok())
                .filter(|n| (1..=32).contains(n))
                .ok_or("concurrency expects 1..32")?,
        };
        let items = Template::parse(value, names)?;
        if !matches!(
            items,
            Template::Array(_) | Template::Expr(Expr::Path(_) | Expr::Function(..))
        ) {
            return Err("for_each needs an array or a reference to one".into());
        }
        Ok(Kind::Each(
            items,
            Box::new(Iteration {
                name: var,
                body,
                concurrency,
                skip,
                stop,
            }),
        ))
    }

    fn kind(
        &mut self,
        key: &str,
        value: Value,
        raw: &mut Raw,
        names: &Names,
        depth: u8,
    ) -> Result<Kind, Issue> {
        let fields = &mut raw.fields;
        match key {
            "set" => Ok(Kind::Set(Template::parse(value, names)?)),
            "assert" => Ok(Kind::Assert(condition(value, names)?)),
            "if" => {
                let test = condition(value, names)?;
                let yes =
                    self.child(raw.yes.take().ok_or("if needs then")?, names.clone(), depth)?;
                let no = raw
                    .no
                    .take()
                    .map(|steps| self.child(steps, names.clone(), depth))
                    .transpose()?;
                Ok(Kind::If(test, yes, no))
            }
            "for_each" | "repeat" => self.iteration(key, value, raw, names, depth),
            "wait_ms" => Ok(Kind::Wait(
                value
                    .as_u64()
                    .filter(|n| *n <= 86_400_000)
                    .ok_or("expected 0..86400000 milliseconds")?,
            )),
            "call" => {
                let name = literal(value, "call")?;
                let signature = self
                    .signatures
                    .get(&name)
                    .ok_or_else(|| format!("unknown workflow `{name}`"))?;
                let args = fields
                    .remove("with")
                    .unwrap_or_else(|| Value::Object(Map::new()));
                let obj = args
                    .as_object()
                    .ok_or("workflow arguments must be a mapping")?;
                if obj.keys().any(|key| !signature.contains_key(key))
                    || signature
                        .iter()
                        .any(|(key, input)| input.default.is_none() && !obj.contains_key(key))
                {
                    return Err(format!("missing or unknown arguments to `{name}`").into());
                }
                self.calls.insert(name.clone());
                Ok(Kind::Call(name, Template::parse(args, names)?))
            }
            _ => {
                let effect = Effect::compile(key, value, fields, names, self.resources)?;
                Ok(Kind::Action(Box::new(ActionStep::new(
                    effect, key, fields,
                )?)))
            }
        }
    }
}
