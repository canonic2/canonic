//! Public diagnostics operations and their Testrun tool names.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Diagnostic {
    Open,
    Start,
    Status,
    Read,
    Stop,
    Close,
    Remove,
    Analyze,
    AnalysisStatus,
    AnalysisCancel,
    Query,
    Compare,
    Capabilities,
    Plan,
    Prepare,
    Project,
    Export,
}

impl Diagnostic {
    pub const ALL: &'static [Self] = &[
        Self::Open,
        Self::Start,
        Self::Status,
        Self::Read,
        Self::Stop,
        Self::Close,
        Self::Remove,
        Self::Analyze,
        Self::AnalysisStatus,
        Self::AnalysisCancel,
        Self::Query,
        Self::Compare,
        Self::Capabilities,
        Self::Plan,
        Self::Prepare,
        Self::Project,
        Self::Export,
    ];
    #[must_use]
    pub fn name(self) -> &'static str {
        match self {
            Self::Open => "diagnostics_open",
            Self::Start => "diagnostics_start",
            Self::Status => "diagnostics_status",
            Self::Read => "diagnostics_read",
            Self::Stop => "diagnostics_stop",
            Self::Close => "diagnostics_close",
            Self::Remove => "diagnostics_remove",
            Self::Analyze => "diagnostics_analyze",
            Self::AnalysisStatus => "diagnostics_analysis_status",
            Self::AnalysisCancel => "diagnostics_analysis_cancel",
            Self::Query => "diagnostics_query",
            Self::Compare => "diagnostics_compare",
            Self::Capabilities => "diagnostics_capabilities",
            Self::Plan => "diagnostics_plan",
            Self::Prepare => "diagnostics_prepare",
            Self::Project => "diagnostics_project",
            Self::Export => "diagnostics_export",
        }
    }
    #[must_use]
    pub fn named(name: &str) -> Option<Self> {
        Self::ALL.iter().copied().find(|op| op.name() == name)
    }
}
