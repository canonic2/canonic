//! The project manager on Supervisor Kit: the IPC client and server, owned-work
//! admission, Hub's control extensions and manager processes.
pub(crate) mod admission;
pub(crate) mod control;
pub(crate) mod handover;
pub(crate) mod processes;
#[cfg(unix)]
pub(crate) mod transport;

#[cfg(unix)]
pub(in crate::workspaces) fn newer_build(candidate: &str, running: &str) -> bool {
    use canonic_supervisor_kit::version::Version;
    Version::parse(candidate)
        .ok()
        .zip(Version::parse(running).ok())
        .is_some_and(|(candidate, running)| candidate.is_newer_than(&running))
}
