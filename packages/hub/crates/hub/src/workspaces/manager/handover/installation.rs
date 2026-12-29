//! Offer a verified installation to an already-serving project manager.
use super::{Selection, succession};
use crate::workspaces::{
    engine::Engine,
    manager::newer_build,
    model::{IPC_VERSION, STATE_VERSION, id},
};
use canonic_mcp_kit::worker::installation::{self, valid_digest};
use canonic_supervisor_kit::core::State;
use std::{
    fs::{self, File},
    os::unix::fs::MetadataExt,
    path::{Path, PathBuf},
    sync::{Arc, atomic::Ordering},
    thread::{self, JoinHandle},
    time::{Duration, Instant},
};

const INTERVAL: Duration = Duration::from_secs(1);
const PIN_BUDGET: Duration = Duration::from_secs(5);
const IMAGE_STORE: &str = ".hub-mcp";

// Match the installation verifier's layout without changing the resident
// MCP fingerprint: connections from the preceding release must still update.
fn anchor(executable: &Path) -> PathBuf {
    let image = executable.parent().filter(|directory| {
        directory
            .parent()
            .is_some_and(|store| store.ends_with(IMAGE_STORE))
            && directory
                .file_name()
                .and_then(|name| name.to_str())
                .is_some_and(valid_digest)
            && executable.ends_with("hub")
    });
    image
        .and_then(|directory| directory.ancestors().nth(2))
        .map_or_else(|| executable.to_owned(), |bin| bin.join("hub"))
}

fn offer(engine: &Arc<Engine>, anchor: &Path, offered: &mut Option<String>) {
    let admission = engine.pins.admission().snapshot();
    if !matches!(admission.state, State::Serving | State::Idle)
        || admission.quiescing
        || admission.handover_fenced
        || admission.retirement_pending
    {
        return;
    }
    let Ok(Some(image)) = installation::read(anchor, IMAGE_STORE, "hub") else {
        return;
    };
    if offered.as_ref() == Some(&image.digest)
        || !newer_build(&image.build, env!("CARGO_PKG_VERSION"))
    {
        return;
    }
    let Ok(_permit) = engine.pins.admission().enter(false) else {
        return;
    };
    // The receipt selects the candidate. Succession still verifies its image,
    // authenticates its readers, and serializes the attempt with client offers.
    if let Ok(request) = id()
        && succession::start(
            engine,
            &request,
            succession::Options {
                version: 1,
                candidate: image.image,
                selection: Some(Selection {
                    build: image.build,
                    protocol: IPC_VERSION,
                    state: STATE_VERSION,
                }),
            },
        )
        .is_ok()
    {
        *offered = Some(image.digest);
    }
}

fn pin(running: &Path, anchor: &Path) -> Option<File> {
    let deadline = Instant::now() + PIN_BUDGET;
    if running == anchor {
        let current = installation::read(anchor, IMAGE_STORE, "hub").ok()??;
        if current.build != env!("CARGO_PKG_VERSION") {
            return None;
        }
        let (_, digest, lease) =
            crate::interface::mcp::verify_handover_image(running, running, deadline).ok()?;
        return (digest == current.digest).then_some(lease);
    }

    // An immutable, leased image can still prove its installation when the
    // publication already points to a different build during startup.
    let lease = crate::interface::mcp::hold_installation_image().ok()??;
    let folder = running.parent()?;
    canonic_supervisor_kit::endpoint::prepare_directory(folder.parent()?).ok()?;
    canonic_supervisor_kit::endpoint::prepare_directory(folder).ok()?;
    let metadata = fs::symlink_metadata(running).ok()?;
    if !metadata.is_file()
        || metadata.uid() != nix::unistd::geteuid().as_raw()
        || metadata.mode() & 0o7777 != 0o500
    {
        return None;
    }
    let digest = succession::image_digest(running, deadline).ok()?;
    (folder.file_name()?.to_str()? == digest).then_some(lease)
}

pub(crate) fn watch(engine: &Arc<Engine>) -> Option<JoinHandle<()>> {
    let running = std::env::current_exe().ok()?.canonicalize().ok()?;
    let anchor = anchor(&running);
    let engine = Arc::clone(engine);
    match thread::Builder::new()
        .name("hub-manager-installation".into())
        .spawn(move || {
            let Some(_lease) = pin(&running, &anchor) else {
                return;
            };
            let mut offered = None;
            while !engine.stopping.load(Ordering::SeqCst) {
                offer(&engine, &anchor, &mut offered);
                thread::park_timeout(INTERVAL);
            }
        }) {
        Ok(thread) => Some(thread),
        Err(error) => {
            eprintln!("hub manager: installation observer unavailable: {error}");
            None
        }
    }
}
