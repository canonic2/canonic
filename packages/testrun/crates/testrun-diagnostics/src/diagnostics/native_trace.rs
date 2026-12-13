//! Native trace envelope constants shared by decoders and collectors.
pub const MAX_ARTIFACT: usize = 4 * 1024 * 1024;
pub const MAX_ENVELOPE: usize = 8 * 1024 * 1024;
pub const ACTIVITY_MONITOR: &str = "Activity Monitor";
pub const ACTIVITY_MONITOR_TABLE: &str = "sysmon-process";
pub const ACTIVITY_MONITOR_FORMAT: &str = "activity-monitor-json";
