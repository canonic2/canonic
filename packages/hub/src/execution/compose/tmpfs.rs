//! Validate container-local tmpfs declarations and compare Docker's inspect evidence.

use super::{Error, Result, Value, resolve};
use std::collections::BTreeSet;

pub(in crate::execution) fn service_mounts(spec: &Value) -> impl Iterator<Item = (&str, &str)> {
    spec["tmpfs"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(Value::as_str)
        .map(|entry| entry.split_once(':').unwrap_or((entry, "")))
}

/// The entries of a JSON list whose `key` is `value`.
fn matching<'a>(list: &'a Value, key: &'a str, value: &'a str) -> impl Iterator<Item = &'a Value> {
    list.as_array()
        .into_iter()
        .flatten()
        .filter(move |entry| entry[key] == value)
}

pub(super) fn validate(spec: &Value, field: &str) -> Result<()> {
    let mut targets = BTreeSet::new();
    let service_field = format!("{field}/tmpfs");
    if let Some(entries) = spec.get("tmpfs")
        && !entries
            .as_array()
            .is_some_and(|list| list.iter().all(Value::is_string))
    {
        return Err(resolve::unsupported(
            &service_field,
            "expected a list of tmpfs paths in the resolved model",
            None,
        ));
    }
    for (target, options) in service_mounts(spec) {
        validate_target(target, &service_field, &mut targets)?;
        if !options.is_empty() && !options.split(',').all(supported_option) {
            return Err(resolve::unsupported(
                &service_field,
                "supported tmpfs options are ro, rw, noexec, nosuid, nodev, size, mode, uid and gid",
                None,
            ));
        }
    }
    let volume_field = format!("{field}/volumes/tmpfs");
    for mount in matching(&spec["volumes"], "type", "tmpfs") {
        resolve::fields(
            mount,
            &["type", "target", "read_only", "tmpfs"],
            &volume_field,
        )?;
        validate_target(
            mount["target"].as_str().unwrap_or_default(),
            &volume_field,
            &mut targets,
        )?;
        resolve::optional_boolean(mount, "read_only", &volume_field)?;
        if let Some(options) = mount.get("tmpfs") {
            resolve::fields(options, &["size", "mode"], &volume_field)?;
            if options
                .get("size")
                .is_some_and(|size| resolve::resolved_bytes(size).is_none())
            {
                return Err(resolve::unsupported(
                    &format!("{volume_field}/size"),
                    "expected a nonnegative byte count in the resolved model",
                    None,
                ));
            }
            if options
                .get("mode")
                .is_some_and(|mode| !matches!(mode.as_u64(), Some(0..=0o7777)))
            {
                return Err(resolve::unsupported(
                    &format!("{volume_field}/mode"),
                    "expected Unix permission bits",
                    None,
                ));
            }
        }
    }
    if let Some(target) = spec["volumes"]
        .as_array()
        .into_iter()
        .flatten()
        .filter(|mount| mount["type"] != "tmpfs")
        .filter_map(|mount| mount["target"].as_str())
        .find(|target| targets.contains(target))
    {
        return Err(duplicate_target(&service_field, target));
    }
    Ok(())
}

fn supported_option(option: &str) -> bool {
    match option.split_once('=') {
        Some(("size" | "mode" | "uid" | "gid", value)) => {
            !value.is_empty() && !value.chars().any(char::is_control)
        }
        Some(_) => false,
        None => matches!(option, "ro" | "rw" | "noexec" | "nosuid" | "nodev"),
    }
}

fn validate_target<'a>(target: &'a str, path: &str, targets: &mut BTreeSet<&'a str>) -> Result<()> {
    if !target.strip_prefix('/').is_some_and(|relative| {
        !relative.chars().any(char::is_control)
            && relative
                .split('/')
                .all(|part| !matches!(part, "" | "." | ".."))
    }) {
        return Err(resolve::unsupported(
            path,
            "expected an absolute tmpfs target without empty, dot or parent components",
            None,
        ));
    }
    if !targets.insert(target) {
        return Err(duplicate_target(path, target));
    }
    Ok(())
}

fn duplicate_target(path: &str, target: &str) -> Error {
    resolve::unsupported(path, &format!("duplicate mount target {target}"), None)
}

pub(super) fn verify(member: &str, spec: &Value, container: &Value) -> Result<()> {
    let host = &container["HostConfig"];
    let mismatch = |target| {
        Error::new(
            "compose_tmpfs_mismatch",
            format!(
                "Compose member {member}: Docker did not confirm the planned tmpfs mount and options at {target}"
            ),
        )
    };
    // Compose sends service tmpfs through HostConfig.Tmpfs. Moby does not
    // include these mounts in its top-level Mounts list.
    for (target, options) in service_mounts(spec) {
        if host["Tmpfs"][target].as_str() != Some(options)
            || !container["Mounts"].is_array()
            || matching(&container["Mounts"], "Destination", target)
                .any(|mount| mount["Type"] != "tmpfs")
            || matching(&host["Mounts"], "Target", target).next().is_some()
        {
            return Err(mismatch(target));
        }
    }
    for expected in matching(&spec["volumes"], "type", "tmpfs") {
        let target = expected["target"].as_str().unwrap_or_default();
        let read_only = expected["read_only"] == true;
        let mut configured = matching(&host["Mounts"], "Target", target);
        let mut mounted = matching(&container["Mounts"], "Destination", target);
        if !configured.next().is_some_and(|mount| {
            mount["Type"] == "tmpfs" && options_match(&expected["tmpfs"], &mount["TmpfsOptions"])
        }) || configured.next().is_some()
            || !mounted
                .next()
                .is_some_and(|mount| mount["Type"] == "tmpfs" && mount["RW"] == !read_only)
            || mounted.next().is_some()
            || host["Tmpfs"].get(target).is_some()
        {
            return Err(mismatch(target));
        }
    }
    Ok(())
}

fn options_match(expected: &Value, observed: &Value) -> bool {
    let size = resolve::resolved_bytes(&expected["size"]).unwrap_or(0);
    let mode = expected["mode"].as_u64().unwrap_or(0);
    (observed.is_null() || observed.is_object())
        && observed.get("SizeBytes").map_or(Some(0), Value::as_i64) == Some(size)
        && observed.get("Mode").map_or(Some(0), Value::as_u64) == Some(mode)
        && (observed["Options"].is_null()
            || observed["Options"].as_array().is_some_and(Vec::is_empty))
}
