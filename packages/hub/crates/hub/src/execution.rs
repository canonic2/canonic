//! Execution: the pure execution graph, manager-side runtime coordination,
//! native processes, ports and routing, and Docker Compose resources.
pub(crate) mod compose;
pub(crate) mod coordination;
pub(crate) use canonic_hub_execution::graph;
pub(crate) mod hooks;
pub(crate) mod process;
pub(crate) mod routing;
pub(crate) mod secrets;
