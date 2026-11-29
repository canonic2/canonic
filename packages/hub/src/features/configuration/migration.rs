//! In-memory conversion of version 1 project configuration to version 2 on
//! every read. Neither source file is rewritten; provenance keeps naming the
//! original file of each converted value.

use super::{BTreeMap, Error, Value, pointer};

/// Convert a parsed version 1 document (already merged with its local
/// overlay) to version 2: long-running process and Compose services stay
/// services, lifecycle jobs become commands, and command `requires` entries
/// become explicit ready edges. Name collisions refuse rather than choosing.
pub(super) fn upgrade(
    value: &mut Value,
    provenance: &mut BTreeMap<String, String>,
) -> Result<(), Error> {
    let source = |provenance: &BTreeMap<String, String>, path: &str| {
        super::source_of(provenance, path).to_owned()
    };
    let mut jobs = Vec::new();
    if let Some(services) = value.get_mut("services").and_then(Value::as_object_mut) {
        for (name, service) in services.iter_mut() {
            let Some(fields) = service.as_object_mut() else {
                continue;
            };
            if fields.remove("lifecycle") == Some(Value::from("job")) {
                if fields.remove("kind") != Some(Value::from("process")) {
                    let path = format!("/services/{}", pointer(name));
                    return Err(Error::new(
                        &source(provenance, &path),
                        &path,
                        "only process jobs of configuration version 1 can become commands",
                    ));
                }
                jobs.push((name.clone(), Value::Object(fields.clone())));
            }
        }
        for (name, _) in &jobs {
            services.remove(name);
        }
    }
    let Some(document) = value.as_object_mut() else {
        return Ok(());
    };
    let commands = document
        .entry("commands")
        .or_insert_with(|| serde_json::json!({}));
    let Some(commands) = commands.as_object_mut() else {
        return Ok(());
    };
    for (name, job) in jobs {
        let (from, to) = (
            format!("/services/{}", pointer(&name)),
            format!("/commands/{}", pointer(&name)),
        );
        if commands.insert(name.clone(), job).is_some() {
            return Err(Error::new(
                &source(provenance, &to),
                &to,
                "a version 1 job and a command share this name; rename one of them",
            ));
        }
        let moved: Vec<(String, String)> = provenance
            .iter()
            .filter(|(path, _)| *path == &from || path.starts_with(&format!("{from}/")))
            .map(|(path, file)| (path.clone(), file.clone()))
            .collect();
        for (path, file) in moved {
            provenance.remove(&path);
            provenance.insert(format!("{to}{}", &path[from.len()..]), file);
        }
    }
    for (name, command) in commands.iter_mut() {
        if let Some(command) = command.as_object_mut() {
            requires_to_edges(name, command, provenance)?;
        }
    }
    document.insert("version".into(), Value::from(2));
    Ok(())
}

/// Replace a version 1 command's `requires` list with ready edges in
/// `depends_on`, keeping the list's file as their provenance.
fn requires_to_edges(
    name: &str,
    command: &mut serde_json::Map<String, Value>,
    provenance: &mut BTreeMap<String, String>,
) -> Result<(), Error> {
    let Some(requires) = command.remove("requires") else {
        return Ok(());
    };
    let path = format!("/commands/{}/requires", pointer(name));
    let file = super::source_of(provenance, &path).to_owned();
    let refuse = |message: &str| Error::new(&file, &path, message);
    let targets = requires
        .as_array()
        .ok_or_else(|| refuse("expected a list of service names"))?;
    let edges = command
        .entry("depends_on")
        .or_insert_with(|| serde_json::json!({}))
        .as_object_mut()
        .ok_or_else(|| refuse("depends_on must be a mapping"))?;
    for target in targets {
        let target = target
            .as_str()
            .ok_or_else(|| refuse("expected a list of service names"))?;
        if edges
            .insert(target.into(), Value::from("ready"))
            .is_some_and(|existing| existing != "ready")
        {
            return Err(refuse(
                "the required service also has another depends_on condition",
            ));
        }
        provenance.insert(
            format!("/commands/{}/depends_on/{}", pointer(name), pointer(target)),
            file.clone(),
        );
    }
    provenance.retain(|entry, _| entry != &path && !entry.starts_with(&format!("{path}/")));
    Ok(())
}

#[cfg(test)]
mod tests {
    use crate::features::configuration::{Configuration, graph, model};
    use std::collections::BTreeMap;

    #[test]
    fn version_one_converts_when_read_and_keeps_its_files() {
        let temp = assert_fs::TempDir::new().unwrap();
        let base = "version: 1\nservices:\n  setup:\n    kind: process\n    lifecycle: job\n    command: [install]\n  api:\n    kind: process\n    command: [api]\n    depends_on: {setup: completed}\n    ready: {exec: {command: [check]}}\ncommands:\n  test:\n    command: [test]\n    requires: [api]\n";
        let local = "version: 1\nenv: {MODE: local}\n";
        std::fs::write(temp.path().join("hub.yml"), base).unwrap();
        std::fs::write(temp.path().join("hub.local.yml"), local).unwrap();
        let config = crate::features::configuration::load(temp.path(), &BTreeMap::new()).unwrap();
        assert_eq!(config.recipe.version, 2);
        assert_eq!(config.recipe.services.len(), 1);
        assert_eq!(config.recipe.commands.len(), 2);
        assert_eq!(
            config.recipe.commands["test"].depends_on["api"],
            model::Condition::Ready
        );
        assert_eq!(
            config.recipe.services["api"].depends_on["setup"],
            model::Condition::Completed
        );
        assert_eq!(config.recipe.env["MODE"], "local");
        assert_eq!(config.provenance["/env/MODE"], "hub.local.yml");
        assert_eq!(config.provenance["/commands/setup/command"], "hub.yml");
        assert_eq!(config.inputs.len(), 2);
        // No converted default target exists.
        assert!(
            graph::Graph::validate(&config.recipe)
                .unwrap()
                .select(&[], false)
                .is_err()
        );
        assert_eq!(
            std::fs::read_to_string(temp.path().join("hub.yml")).unwrap(),
            base
        );
        assert_eq!(
            std::fs::read_to_string(temp.path().join("hub.local.yml")).unwrap(),
            local
        );
    }

    #[test]
    fn converted_errors_name_the_original_file() {
        let error = Configuration::parse(
            "version: 1\nservices:\n  api:\n    kind: process\n    command: [api]\n    ports: {PORT: {protocol: tcp}}\n  worker:\n    kind: process\n    command: [worker, '${hub.ports.PORT}']\n",
            None,
            &BTreeMap::new(),
        )
        .err()
        .unwrap();
        assert_eq!(error.source_file, "hub.yml", "{error}");
        assert!(error.field.starts_with("/services/worker"), "{error}");
    }

    #[test]
    fn colliding_names_refuse_instead_of_choosing_a_target() {
        let error = Configuration::parse(
            "version: 1\nservices:\n  setup:\n    kind: process\n    lifecycle: job\n    command: [install]\ncommands:\n  setup:\n    command: [other]\n",
            None,
            &BTreeMap::new(),
        )
        .err()
        .unwrap();
        assert!(error.message.contains("share this name"), "{error}");
    }
}
