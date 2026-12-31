//! Decide which operations require exclusive input authority on either engine.
use super::contract::Request;

#[expect(
    clippy::too_many_lines,
    reason = "One policy table keeps every browser operation's fencing classification visible together"
)]
pub fn fenced(request: &Request) -> bool {
    match request {
        Request::NetworkRoute {
            action: crate::browser::routing::HandlerAction::List {},
            ..
        } => false,
        Request::DiagnosticsArgumentsList { .. }
        | Request::DiagnosticsArgumentsRemove { .. }
        | Request::DiagnosticsArgumentsSet { enabled: false, .. } => false,
        Request::WebMcpDebug { action, .. } if action.responsive() => false,
        Request::WebMcp { action, .. } if action.responsive() => false,
        Request::BrowserExtension {
            action: crate::browser::extensions::Action::List { .. },
        } => false,
        Request::BrowserPwa {
            action: crate::browser::pwa::Action::List { .. },
        } => false,
        Request::ContextDebugger { action, .. } => action.fenced(),
        Request::PageDebugger {
            action:
                crate::browser::debugging::Action::Status { .. }
                | crate::browser::debugging::Action::Variables { .. }
                | crate::browser::debugging::Action::Resume { .. }
                | crate::browser::debugging::Action::Disable
                | crate::browser::debugging::Action::BreakpointRemove { .. },
            ..
        } => false,
        Request::Batch { requests } => requests.iter().any(fenced),
        Request::ContextList {}
        | Request::HttpContextList {}
        | Request::HttpRequestInputRemove { .. }
        | Request::HttpRequestInputsSet { enabled: false, .. }
        | Request::HarRegister { .. }
        | Request::HarList {}
        | Request::HarCaptureStart { .. }
        | Request::HarCaptureStatus { .. }
        | Request::HarCaptureStop { .. }
        | Request::HarFinalize { .. }
        | Request::HarRemove { .. }
        | Request::HttpContextRemove { .. }
        | Request::HttpContextDispose { .. }
        | Request::HttpContextRead { .. }
        | Request::HttpResponseBodyRead { .. }
        | Request::HttpResponseDispose { .. }
        | Request::HttpContextCookiesClear { .. }
        | Request::HttpContextCookiesAdd { .. }
        | Request::HttpContextCookiesRead { .. }
        | Request::HttpContextStorageState { .. }
        | Request::HttpEvidenceFinalize { .. }
        | Request::HttpResponseFinalize { .. }
        | Request::HttpResponseDiscard { .. }
        | Request::HttpResponseRead { .. }
        | Request::HttpResponseRemove { .. }
        | Request::HttpEvidenceList {}
        | Request::HttpEvidenceRead { .. }
        | Request::HttpEvidenceRemove { .. }
        | Request::BindingList { .. }
        | Request::WebSocketRouteList { .. }
        | Request::BindingRead { .. }
        | Request::PageList {}
        | Request::PageRead { .. }
        | Request::PageStyles { .. }
        | Request::PageWait { .. }
        | Request::PageScreenshot { .. }
        | Request::CaptureCompare { .. }
        | Request::PageSnapshot { .. }
        | Request::FixtureList {}
        | Request::FixtureVerify { .. }
        | Request::DownloadList {}
        | Request::DownloadStatus { .. }
        | Request::DiagnosticsRead { .. }
        | Request::DeveloperStatus { .. }
        | Request::DeveloperClose { .. }
        | Request::ProfileStop { .. }
        | Request::ProfileTakeCoverage { .. }
        | Request::HeapStop { .. }
        | Request::ProfileStatus { .. }
        | Request::TraceStatus {}
        | Request::TraceStop { .. }
        | Request::TraceChunkStop {}
        | Request::TraceGroupEnd {}
        | Request::DeveloperEvidenceList { .. }
        | Request::DeveloperEvidenceFinalize { .. }
        | Request::DeveloperEvidenceRemove { .. }
        | Request::NetworkRead { .. }
        | Request::NetworkEvidenceList { .. }
        | Request::NetworkEvidenceRemove { .. }
        | Request::DiagnosticsWait { .. }
        | Request::EventsRead { .. }
        | Request::EventsWait { .. }
        | Request::PreviewStatus { .. }
        | Request::RecordingStatus { .. }
        | Request::PageInitScriptList { .. }
        | Request::ContextInitScriptList { .. }
        | Request::WorkerList { .. }
        | Request::ContextWorkerList { .. }
        | Request::PreviewStart { .. }
        | Request::RecordingStart { .. }
        | Request::DiagnosticsStart { .. }
        | Request::DiagnosticsStop { .. }
        | Request::FixtureRegister { .. }
        | Request::DirectoryRegister { .. }
        | Request::StorageRegister { .. }
        | Request::StorageExport { .. }
        | Request::StorageForget { .. }
        | Request::ContextClose { .. }
        | Request::PageClose { .. }
        | Request::HandleDispose { .. }
        | Request::DownloadCancel { .. }
        | Request::DownloadDelete { .. }
        | Request::PreviewStop { .. }
        | Request::RecordingStop { .. }
        | Request::InputRelease {} => false,
        _ => true,
    }
}
