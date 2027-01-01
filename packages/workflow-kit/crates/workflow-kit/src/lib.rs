//! One versioned workflow format for tests and automations.
//!
//! Parse and validate the whole document before offering any work to the
//! host. A [`Run`] advances on host time, emitting scoped, typed requests.
//! File contents, account tokens, clocks and I/O stay with the host.
mod action;
pub mod agent;
mod contract;
mod execution;
mod expression;
mod plan;
mod template;
mod yaml;

pub use action::{
    Action, Agent, AgentSource, Capability, Driver, DriverArguments, Language, Source, Target,
};
pub use canonic_workflow_kit_scripts as script;
pub use contract::Contract;
pub use execution::{Completion, Dispatch, Event, Failure, FailureKind, Run, RunError};
pub use plan::{Error, Input, Trigger, Type, Workflow};
pub use serde_json::{Map, Value};

/// Editor schema for version 1. Scope and resource checks run in [`Workflow::parse`].
pub const SCHEMA: &str = include_str!("workflow.schema.json");
