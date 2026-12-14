//! Hub's filesystem and runtime admission adapter for project configuration.
//! The configuration language and static graph live in canonic-hub-configuration.
mod files;
pub(crate) use canonic_hub_configuration::{
    Configuration, Error, MAX_BYTES, Recipe, graph, hooks, location, member_route_name, model,
    schema, secrets, variable_name,
};
#[cfg(unix)]
pub(crate) use canonic_hub_configuration::{
    ValidatedRecipe, docker_label, reserved_environment, tokens,
};
#[cfg(any(unix, test))]
pub(crate) use canonic_hub_configuration::{validate_compose_argv, validate_compose_service};
pub(crate) use files::{initialize, load, load_at};
#[cfg(test)]
mod tests;
