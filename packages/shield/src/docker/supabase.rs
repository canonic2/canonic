//! Read-only verification of both legacy Supabase database routes.
use super::{Error, State, engine::Engine, full_id};
use serde::Deserialize;
use std::{collections::BTreeMap, path::Path, time::Instant};

#[cfg(test)]
mod tests;

#[derive(Deserialize)]
#[serde(rename_all = "PascalCase")]
struct Container {
    id: String,
    name: String,
    state: State,
    config: Config,
    host_config: HostConfig,
    network_settings: NetworkSettings,
    mounts: Vec<Mount>,
}

#[derive(Deserialize)]
#[serde(rename_all = "PascalCase")]
struct Config {
    image: String,
    labels: BTreeMap<String, String>,
}

#[derive(Deserialize)]
#[serde(rename_all = "PascalCase")]
struct HostConfig {
    privileged: bool,
    network_mode: String,
}

#[derive(Deserialize)]
#[serde(rename_all = "PascalCase")]
struct NetworkSettings {
    ports: BTreeMap<String, Option<Vec<Binding>>>,
    networks: BTreeMap<String, Endpoint>,
}

#[derive(Deserialize)]
#[serde(rename_all = "PascalCase")]
struct Binding {
    host_ip: String,
    host_port: String,
}

#[derive(Deserialize)]
#[serde(rename_all = "PascalCase")]
struct Endpoint {
    #[serde(rename = "NetworkID")]
    network_id: String,
    aliases: Option<Vec<String>>,
    #[serde(rename = "DNSNames")]
    dns_names: Option<Vec<String>>,
}

impl Endpoint {
    fn owns_db_alias(&self) -> bool {
        self.aliases
            .iter()
            .chain(&self.dns_names)
            .flatten()
            .any(|name| name.eq_ignore_ascii_case("db"))
    }
}

#[derive(Deserialize)]
#[serde(rename_all = "PascalCase")]
struct Mount {
    #[serde(rename = "Type")]
    kind: String,
    #[serde(default)]
    name: String,
}

#[derive(Deserialize)]
#[serde(rename_all = "PascalCase")]
struct Network {
    id: String,
    name: String,
    driver: String,
    scope: String,
    #[expect(
        clippy::zero_sized_map_values,
        reason = "Docker sends a JSON object keyed by container ID; skip unneeded member metadata during decoding"
    )]
    containers: BTreeMap<String, serde::de::IgnoredAny>,
}

#[derive(Deserialize)]
#[serde(rename_all = "PascalCase")]
struct Member {
    id: String,
    name: String,
    network_settings: MemberNetworks,
}

#[derive(Deserialize)]
#[serde(rename_all = "PascalCase")]
struct MemberNetworks {
    networks: BTreeMap<String, Endpoint>,
}

#[derive(Deserialize)]
#[serde(rename_all = "PascalCase")]
struct Volume {
    driver: String,
    options: Option<BTreeMap<String, String>>,
}

pub(crate) fn verified(
    socket: &Path,
    id: &str,
    project_id: &str,
    port: u16,
    deadline: Instant,
) -> bool {
    verify(socket, id, project_id, port, deadline).unwrap_or(false)
}

fn verify(
    socket: &Path,
    id: &str,
    project_id: &str,
    port: u16,
    deadline: Instant,
) -> Result<bool, Error> {
    if !full_id(id)
        || project_id.is_empty()
        || project_id.len() > 64
        || !project_id
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || matches!(b, b'-' | b'_'))
    {
        return Ok(false);
    }
    let engine = Engine::open_until(socket, deadline)?;
    engine.identity()?;
    let container: Container = engine.get(&format!("/containers/{id}/json"))?;
    let name = format!("supabase_db_{project_id}");
    let network = format!("supabase_network_{project_id}");
    if !container.matches(id, project_id, &name, &network, port) {
        return Ok(false);
    }
    let endpoint = &container.network_settings.networks[&network];
    let members: Network = engine.get(&format!("/networks/{}", endpoint.network_id))?;
    if members.id != endpoint.network_id
        || members.name != network
        || members.driver != "bridge"
        || members.scope != "local"
        || !members.containers.contains_key(id)
        || members.containers.len() > 24
    {
        return Ok(false);
    }
    for other in members.containers.keys().filter(|other| *other != id) {
        if !full_id(other) {
            return Ok(false);
        }
        // Only this container may answer to the bare runner's "db" hostname.
        let member: Member = engine.get(&format!("/containers/{other}/json"))?;
        if member.id != *other
            || member.name.eq_ignore_ascii_case("/db")
            || member
                .network_settings
                .networks
                .get(&network)
                .is_none_or(|entry| entry.network_id != members.id || entry.owns_db_alias())
        {
            return Ok(false);
        }
    }
    let volume: Volume = engine.get(&format!("/volumes/{name}"))?;
    engine.revalidate()?;
    Ok(volume.driver == "local" && volume.options.is_none_or(|options| options.is_empty()))
}

impl Container {
    fn matches(&self, id: &str, project_id: &str, name: &str, network: &str, port: u16) -> bool {
        self.id == id
            && self.name.strip_prefix('/') == Some(name)
            && self.state.running
            && !self.state.paused
            && !self.state.restarting
            && self
                .config
                .labels
                .get("com.supabase.cli.project")
                .map(String::as_str)
                == Some(project_id)
            && ["supabase/postgres:", "public.ecr.aws/supabase/postgres:"]
                .iter()
                .any(|prefix| self.config.image.starts_with(prefix))
            && !self.host_config.privileged
            && self.host_config.network_mode == network
            && self
                .mounts
                .iter()
                .filter(|mount| mount.kind == "volume")
                .count()
                == 1
            && self
                .mounts
                .iter()
                .all(|mount| mount.kind == "tmpfs" || mount.kind == "volume" && mount.name == name)
            && self
                .network_settings
                .networks
                .get(network)
                .is_some_and(|endpoint| full_id(&endpoint.network_id) && endpoint.owns_db_alias())
            && self
                .network_settings
                .ports
                .get("5432/tcp")
                .and_then(Option::as_ref)
                .is_some_and(|bindings| {
                    bindings.iter().any(|binding| {
                        matches!(binding.host_ip.as_str(), "0.0.0.0" | "127.0.0.1")
                            && binding.host_port.parse() == Ok(port)
                    })
                })
    }
}
