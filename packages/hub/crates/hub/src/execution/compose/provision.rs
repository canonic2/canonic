//! Image acquisition/build before container creation, which runs until Docker
//! exits or the execution stops, and anonymous-volume refusal.

use super::{Command, Error, Plan, Result, Value, process, storage};
use std::{
    path::{Path, PathBuf},
    time::Duration,
};

/// Prepares every image, then pins them in the group's saved model at `path`.
pub(super) fn images(
    plan: &Plan,
    command: &Command,
    path: &Path,
    directory: &Path,
    stopped: &impl Fn() -> bool,
) -> Result<()> {
    let services = plan.model["services"]
        .as_object()
        .ok_or_else(|| Error::new("compose_model", "services missing"))?;
    if services.values().any(|s| s.get("build").is_some()) {
        build(plan, command, path, None, directory, stopped)?;
    }
    let mut model = plan.model.clone();
    let healthy = healthy_services(plan);
    for name in services.keys() {
        let image = image(
            plan,
            command,
            name,
            healthy.contains(name),
            directory,
            stopped,
        )?;
        pin(&mut model["services"][name], image);
    }
    save(path, &model)?;
    plan.verify_startup_inputs()
}

/// Prepares one member's image and returns the model that creates its container.
/// The other members keep running, so their images are neither built nor pulled.
pub(super) fn member(
    plan: &Plan,
    command: &Command,
    name: &str,
    wait_ready: bool,
    directory: &Path,
    stopped: &impl Fn() -> bool,
) -> Result<PathBuf> {
    let path = directory.join("compose.json");
    if plan.model["services"][name].get("build").is_some() {
        save(&path, &plan.model)?;
        build(plan, command, &path, Some(name), directory, stopped)?;
    }
    let healthy = wait_ready || healthy_services(plan).contains(name);
    let image = image(plan, command, name, healthy, directory, stopped)?;
    let mut model = plan.model.clone();
    pin(&mut model["services"][name], image);
    save(&path, &model)?;
    plan.verify_startup_inputs()?;
    Ok(path)
}

fn healthy_services(plan: &Plan) -> std::collections::BTreeSet<String> {
    let completed = super::resolve::completed_services(&plan.model);
    super::resolve::healthy_services(plan, &plan.model, &completed)
}

fn build(
    plan: &Plan,
    command: &Command,
    model: &Path,
    member: Option<&str>,
    directory: &Path,
    stopped: &impl Fn() -> bool,
) -> Result<()> {
    let mut args = plan.compose_args(model)?;
    args.push("build");
    args.extend(member);
    process::logged(
        command,
        &plan.endpoint,
        &args,
        process::NO_DEADLINE,
        stopped,
        directory,
    )
    .map(|_| ())
    .map_err(|error| acquisition_error("compose_build_failed", error))
}

/// Returns the identity of a member's verified image, pulling it when needed.
fn image(
    plan: &Plan,
    command: &Command,
    name: &str,
    healthy: bool,
    directory: &Path,
    stopped: &impl Fn() -> bool,
) -> Result<Value> {
    let service = &plan.model["services"][name];
    let image = service["image"]
        .as_str()
        .ok_or_else(|| Error::new("compose_image", "image missing"))?;
    let mut inspected = plan.json(command, &["image", "inspect", image]);
    if (inspected.is_err() || service["pull_policy"] == "always")
        && service.get("build").is_none()
        && service["pull_policy"] != "never"
    {
        plan.verify_engine(
            command,
            Duration::from_secs(10),
            stopped,
            super::EngineCheck::Startup,
        )?;
        process::logged(
            command,
            &plan.endpoint,
            &["image", "pull", image],
            process::NO_DEADLINE,
            stopped,
            directory,
        )
        .map_err(|error| acquisition_error("compose_pull_failed", error))?;
        inspected = plan.json(command, &["image", "inspect", image]);
    }
    let inspected = inspected?;
    validate_mounts(&inspected[0], service)?;
    if healthy {
        validate_health(&inspected[0], service).map_err(|error| {
            Error::new(
                &error.code,
                format!("services/{name}/healthcheck: {}", error.message),
            )
        })?;
    }
    Ok(inspected[0]["Id"].clone())
}

fn pin(service: &mut Value, image: Value) {
    service["image"] = image;
    service["pull_policy"] = serde_json::json!("never");
    service.as_object_mut().expect("service").remove("build");
}

fn save(path: &Path, model: &Value) -> Result<()> {
    storage::atomic(
        path,
        &serde_json::to_vec(model)
            .map_err(|_| Error::new("compose_plan", "cannot encode the Compose model"))?,
    )
}

fn acquisition_error(code: &str, error: Error) -> Error {
    if matches!(error.code.as_str(), "compose_timeout" | "compose_cancelled") {
        error
    } else {
        Error::new(code, error.to_string())
    }
}

fn validate_health(image: &Value, service: &Value) -> Result<()> {
    let test = service["healthcheck"]
        .get("test")
        .unwrap_or(&image["Config"]["Healthcheck"]["Test"]);
    if service["healthcheck"]["disable"] == true
        || !test
            .as_array()
            .is_some_and(|test| test.len() >= 2 && test[0] != "NONE")
    {
        return Err(Error::new(
            "compose_healthcheck",
            "healthy readiness, --wait-ready or a service_healthy dependency needs an enabled service or image health check",
        ));
    }
    Ok(())
}

fn validate_mounts(image: &Value, service: &Value) -> Result<()> {
    if image["Id"].as_str().is_none() {
        return Err(Error::new("compose_image", "image identity missing"));
    }
    for target in image["Config"]["Volumes"]
        .as_object()
        .into_iter()
        .flat_map(|m| m.keys())
    {
        if !service["volumes"].as_array().is_some_and(|mounts| {
            mounts
                .iter()
                .any(|mount| mount["target"].as_str() == Some(target))
        }) && !super::tmpfs::service_mounts(service).any(|(mount, _)| mount == target)
        {
            return Err(Error::new(
                "compose_anonymous_volume",
                "image declares an unbound volume; declare a supported mount for every image volume",
            ));
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn acquisition_failures_preserve_timeout_cancellation_and_exit_evidence() {
        for code in ["compose_timeout", "compose_cancelled", "compose_failed"] {
            let error = acquisition_error(
                "compose_build_failed",
                Error::new(
                    code,
                    "Docker compose build; deadline_ms=300000; exit_code=Some(7)",
                ),
            );
            assert_eq!(
                error.code,
                if code == "compose_failed" {
                    "compose_build_failed"
                } else {
                    code
                }
            );
            assert!(error.message.contains("deadline_ms=300000"));
            assert!(error.message.contains("exit_code=Some(7)"));
        }
    }

    #[test]
    fn healthy_readiness_accepts_image_checks_and_respects_service_overrides() {
        let image = json!({"Config":{"Healthcheck":{"Test":["CMD","true"]}}});
        validate_health(&image, &json!({})).unwrap();
        validate_health(&image, &json!({"healthcheck":{"interval":"1s"}})).unwrap();
        validate_health(
            &json!({}),
            &json!({"healthcheck":{"test":["CMD-SHELL","true"]}}),
        )
        .unwrap();
        for service in [
            json!({"healthcheck":{"disable":true}}),
            json!({"healthcheck":{"test":["NONE"]}}),
        ] {
            assert_eq!(
                validate_health(&image, &service).unwrap_err().code,
                "compose_healthcheck"
            );
        }
        assert_eq!(
            validate_health(&json!({}), &json!({})).unwrap_err().code,
            "compose_healthcheck"
        );
    }

    #[test]
    fn image_declared_volumes_require_explicit_owned_mounts() {
        let image = json!({"Id":"sha256:fixture","Config":{"Volumes":{"/var/lib/database":{}}}});
        assert_eq!(
            validate_mounts(&image, &json!({})).unwrap_err().code,
            "compose_anonymous_volume"
        );
        for service in [
            json!({"volumes":[{"type":"volume","source":"data","target":"/var/lib/database"}]}),
            json!({"volumes":[{"type":"tmpfs","target":"/var/lib/database"}]}),
            json!({"tmpfs":["/var/lib/database:mode=755"]}),
        ] {
            assert!(validate_mounts(&image, &service).is_ok());
        }
        assert_eq!(
            validate_mounts(&json!({}), &json!({})).unwrap_err().code,
            "compose_image"
        );
        assert!(validate_mounts(&json!({"Id":"sha256:fixture"}), &json!({})).is_ok());
    }
}
