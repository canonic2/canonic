//! Pure target graph validation and selection. This module never resolves tools,
//! reads a checkout, allocates resources or starts a process.

use super::model::{Condition, Recipe};
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum TargetKind {
    Service,
    Command,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Error {
    pub field: String,
    pub message: String,
}

impl Error {
    fn new(field: impl Into<String>, message: impl Into<String>) -> Self {
        Self {
            field: field.into(),
            message: message.into(),
        }
    }
}

#[derive(Debug, Clone, Deserialize, Serialize)]
pub struct Node {
    pub kind: TargetKind,
    pub depends_on: BTreeMap<String, Condition>,
}

/// Dependency-first immutable selection. Service references include paths
/// through completed commands; endpoint visibility follows ready edges only.
#[derive(Debug, Clone, Deserialize, Serialize)]
pub struct Selection {
    pub roots: Vec<String>,
    pub order: Vec<String>,
    pub nodes: BTreeMap<String, Node>,
    pub service_references: BTreeSet<String>,
    pub visible_ports: BTreeMap<String, BTreeSet<String>>,
}

impl Selection {
    pub fn ready_dependencies<'a>(&'a self, target: &str) -> impl Iterator<Item = &'a str> {
        let ready = move |name: &str| {
            self.nodes[name]
                .depends_on
                .iter()
                .filter_map(|(name, condition)| {
                    (*condition == Condition::Ready).then_some(name.as_str())
                })
        };
        let mut pending: Vec<_> = ready(target).collect();
        let mut visited = BTreeSet::new();
        std::iter::from_fn(move || {
            while let Some(name) = pending.pop() {
                if visited.insert(name) {
                    pending.extend(ready(name));
                    return Some(name);
                }
            }
            None
        })
    }

    pub fn borrowed_env(
        &self,
        recipe: &Recipe,
        target: &str,
    ) -> Result<BTreeMap<String, String>, Error> {
        let mut environment = BTreeMap::new();
        for name in self.ready_dependencies(target) {
            if let Some(service) = recipe.services.get(name)
                && service.kind == super::model::Kind::Borrowed
            {
                for (key, value) in &service.env {
                    if environment
                        .insert(key.clone(), value.clone())
                        .is_some_and(|previous| previous != *value)
                    {
                        return Err(Error::new(
                            format!("/{}/{target}/depends_on", section(self.nodes[target].kind)),
                            format!("borrowed services supply different values for {key}"),
                        ));
                    }
                }
            }
        }
        Ok(environment)
    }
}

#[derive(Debug)]
pub struct Graph {
    nodes: BTreeMap<String, Node>,
    order: Vec<String>,
    own_ports: BTreeMap<String, BTreeSet<String>>,
    visible_ports: BTreeMap<String, BTreeSet<String>>,
}

#[cfg(any(test, feature = "test-support"))]
thread_local! {
    static VALIDATIONS: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

/// Number of static validations on this thread, for cost assertions.
#[cfg(any(test, feature = "test-support"))]
pub fn validation_count() -> usize {
    VALIDATIONS.with(std::cell::Cell::get)
}

fn validate_route_names(recipe: &Recipe) -> Result<(), Error> {
    let mut names = recipe.services.keys().cloned().collect::<BTreeSet<_>>();
    for (target, service) in &recipe.services {
        for route in service.routes.keys() {
            let alias = super::member_route_name(target, route);
            if alias.len() > 63 || !names.insert(alias) {
                return Err(Error::new(
                    format!("/services/{target}/routes/{route}"),
                    "combined target-route name must be unique and at most 63 characters",
                ));
            }
        }
    }
    Ok(())
}

impl Graph {
    pub fn validate(recipe: &Recipe) -> Result<Self, Error> {
        #[cfg(any(test, feature = "test-support"))]
        VALIDATIONS.with(|count| count.set(count.get() + 1));
        let mut nodes = BTreeMap::new();
        let mut own_ports = BTreeMap::new();
        validate_route_names(recipe)?;
        for (name, service) in &recipe.services {
            if recipe.commands.contains_key(name) {
                return Err(Error::new(
                    format!("/commands/{name}"),
                    "target name is already a service",
                ));
            }
            if service.lifecycle.is_some() || service.timeout_ms.is_some() {
                return Err(Error::new(
                    format!("/services/{name}"),
                    "services are long-running; declare finite work under commands",
                ));
            }
            nodes.insert(
                name.clone(),
                Node {
                    kind: TargetKind::Service,
                    depends_on: service.depends_on.clone(),
                },
            );
            own_ports.insert(name.clone(), service.ports.keys().cloned().collect());
        }
        for (name, command) in &recipe.commands {
            if !command.requires.is_empty() {
                return Err(Error::new(
                    format!("/commands/{name}/requires"),
                    "use explicit depends_on conditions",
                ));
            }
            let mut depends_on = command.depends_on.clone();
            if let Some(compose) = &command.compose {
                depends_on
                    .entry(compose.target.clone())
                    .or_insert(Condition::Started);
            }
            nodes.insert(
                name.clone(),
                Node {
                    kind: TargetKind::Command,
                    depends_on,
                },
            );
            own_ports.insert(name.clone(), BTreeSet::new());
        }
        for (name, node) in &nodes {
            for (dependency, condition) in &node.depends_on {
                let field = format!("/{}/{name}/depends_on/{dependency}", section(node.kind));
                let target = nodes
                    .get(dependency)
                    .ok_or_else(|| Error::new(&field, "unknown target dependency"))?;
                let valid = match condition {
                    Condition::Ready => {
                        target.kind == TargetKind::Service
                            && recipe.services[dependency].ready.is_some()
                    }
                    Condition::Completed => target.kind == TargetKind::Command,
                    Condition::Started => {
                        target.kind == TargetKind::Service && node.kind == TargetKind::Command
                    }
                };
                if !valid {
                    return Err(Error::new(
                        field,
                        "ready requires a checked service; completed requires a finite command",
                    ));
                }
            }
        }
        let mut order = Vec::new();
        let mut visiting = Vec::new();
        let mut visited = BTreeSet::new();
        for name in nodes.keys() {
            visit(name, &nodes, &mut visiting, &mut visited, &mut order)?;
        }
        // Dependency-first order lets every ready-edge closure reuse its
        // dependencies' results instead of traversing the DAG for every node.
        let mut visible_ports = BTreeMap::<String, BTreeSet<String>>::new();
        for name in &order {
            let mut ports = own_ports[name].clone();
            for (dependency, condition) in &nodes[name].depends_on {
                if *condition == Condition::Ready {
                    ports.extend(visible_ports[dependency].iter().cloned());
                }
            }
            visible_ports.insert(name.clone(), ports);
        }
        let graph = Self {
            nodes,
            order,
            own_ports,
            visible_ports,
        };
        graph.validate_ports(recipe)?;
        Ok(graph)
    }

    #[must_use]
    pub fn contains_target(&self, target: &str) -> bool {
        self.nodes.contains_key(target)
    }

    /// Borrowed names for callers that need closure membership, without owning
    /// copies of its edges, nodes or endpoint sets.
    pub fn selection_order(
        &self,
        roots: &[String],
        detach: bool,
    ) -> Result<impl Iterator<Item = &str>, Error> {
        if roots.is_empty() {
            return Err(Error::new(
                "/targets",
                "select at least one explicit target",
            ));
        }
        let mut selected = BTreeSet::new();
        let mut distinct = BTreeSet::new();
        for root in roots {
            let (name, node) = self
                .nodes
                .get_key_value(root)
                .ok_or_else(|| Error::new("/targets", format!("unknown target: {root}")))?;
            if !distinct.insert(root) {
                return Err(Error::new(
                    "/targets",
                    format!("duplicate root target: {root}"),
                ));
            }
            if detach && node.kind != TargetKind::Service {
                return Err(Error::new(
                    "/detach",
                    "detached execution requires service roots only",
                ));
            }
            self.collect(name, &mut selected);
        }
        Ok(self
            .order
            .iter()
            .map(String::as_str)
            .filter(move |name| selected.contains(name)))
    }

    pub fn select(&self, roots: &[String], detach: bool) -> Result<Selection, Error> {
        let order: Vec<_> = self
            .selection_order(roots, detach)?
            .map(str::to_owned)
            .collect();
        let nodes = order
            .iter()
            .map(|name| (name.clone(), self.nodes[name].clone()))
            .collect();
        let service_references = order
            .iter()
            .filter(|name| self.nodes[*name].kind == TargetKind::Service)
            .cloned()
            .collect();
        let visible_ports = order
            .iter()
            .map(|name| (name.clone(), self.visible_ports[name].clone()))
            .collect();
        Ok(Selection {
            roots: roots.to_vec(),
            order,
            nodes,
            service_references,
            visible_ports,
        })
    }

    fn collect<'a>(&'a self, name: &'a str, selected: &mut BTreeSet<&'a str>) {
        if selected.insert(name) {
            for dependency in self.nodes[name].depends_on.keys() {
                self.collect(dependency, selected);
            }
        }
    }

    /// Commands that complete before `target` starts, in dependency order. Every
    /// edge to a command waits for its completion, so indirect ones count too.
    pub fn preceding_commands<'a>(&'a self, target: &str) -> impl Iterator<Item = &'a str> {
        let mut closure = BTreeSet::new();
        if let Some((name, _)) = self.nodes.get_key_value(target) {
            self.collect(name, &mut closure);
            closure.remove(name.as_str());
        }
        self.order.iter().map(String::as_str).filter(move |name| {
            closure.contains(name) && self.nodes[*name].kind == TargetKind::Command
        })
    }

    pub fn visible_ports(&self, name: &str) -> Result<&BTreeSet<String>, Error> {
        self.visible_ports
            .get(name)
            .ok_or_else(|| Error::new("/targets", format!("unknown target: {name}")))
    }

    fn validate_ports(&self, recipe: &Recipe) -> Result<(), Error> {
        for (name, node) in &self.nodes {
            let ports = &self.visible_ports[name];
            let field = format!("/{}/{name}", section(node.kind));
            let check = |text: &str, path: String| {
                super::tokens::expand(text, ports, None)
                    .map(|_| ())
                    .map_err(|error| {
                        let owner = self.own_ports.iter().find_map(|(target, names)| {
                            names.iter().find(|port| error.contains(&format!("${{hub.ports.{port}}}")))
                                .map(|port| format!("; ${{hub.ports.{port}}} belongs to {target}; declare an explicit ready dependency from {name} to {target}"))
                        }).unwrap_or_default();
                        let user = if path.starts_with("/env/") {
                            format!(" for {name}, which uses this top-level value")
                        } else {
                            String::new()
                        };
                        Error::new(
                            path,
                            format!("{error}; token requires an owned port or an explicit ready dependency{user}{owner}"),
                        )
                    })
            };
            let (arguments, environment) = match node.kind {
                TargetKind::Service => {
                    let service = &recipe.services[name];
                    if let Some(ready) = &service.ready {
                        if let Some(http) = &ready.http {
                            check(&http.url, format!("{field}/ready/http/url"))?;
                        }
                        if let Some(exec) = &ready.exec {
                            for (index, argument) in exec.command.iter().enumerate() {
                                check(argument, format!("{field}/ready/exec/command/{index}"))?;
                            }
                        }
                    }
                    (service.command.as_deref().unwrap_or_default(), &service.env)
                }
                TargetKind::Command => {
                    let command = &recipe.commands[name];
                    if let Some(compose) = &command.compose {
                        for (step, action) in compose.steps.iter().enumerate() {
                            use super::model::ComposeStep;
                            let (kind, argv) = match action {
                                ComposeStep::Exec(argv) => ("exec", argv),
                                ComposeStep::ExecDirect(argv) => ("exec_direct", argv),
                                ComposeStep::Restart { .. } => continue,
                            };
                            for (index, argument) in argv.iter().enumerate() {
                                check(
                                    argument,
                                    format!("{field}/compose/steps/{step}/{kind}/{index}"),
                                )?;
                            }
                        }
                    }
                    (command.command.as_slice(), &command.env)
                }
            };
            for (index, argument) in arguments.iter().enumerate() {
                check(argument, format!("{field}/command/{index}"))?;
            }
            // A top-level value the target does not override is reported where
            // it is written, so its file is the one that set it.
            for (key, value) in &recipe.env {
                if !environment.contains_key(key) {
                    check(value, format!("/env/{key}"))?;
                }
            }
            for (key, value) in environment {
                check(value, format!("{field}/env/{key}"))?;
            }
        }
        Ok(())
    }
}

fn section(kind: TargetKind) -> &'static str {
    match kind {
        TargetKind::Service => "services",
        TargetKind::Command => "commands",
    }
}

fn visit(
    name: &str,
    nodes: &BTreeMap<String, Node>,
    visiting: &mut Vec<String>,
    visited: &mut BTreeSet<String>,
    order: &mut Vec<String>,
) -> Result<(), Error> {
    if visited.contains(name) {
        return Ok(());
    }
    if let Some(at) = visiting.iter().position(|node| node == name) {
        let mut cycle = visiting[at..].to_vec();
        cycle.push(name.into());
        return Err(Error::new(
            format!("/{}/{name}/depends_on", section(nodes[name].kind)),
            format!("dependency cycle: {}", cycle.join(" -> ")),
        ));
    }
    visiting.push(name.into());
    for dependency in nodes[name].depends_on.keys() {
        visit(dependency, nodes, visiting, visited, order)?;
    }
    visiting.pop();
    visited.insert(name.into());
    order.push(name.into());
    Ok(())
}

#[cfg(test)]
mod tests;
