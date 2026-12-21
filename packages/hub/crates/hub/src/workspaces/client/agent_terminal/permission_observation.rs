//! The launch selection is live owner data, including for a foreground turn
//! that has no interactive terminal to attach to.

use super::{
    AsFd, Duration, Errno, Listener, OBSERVE, Path, PollFd, PollFlags, PollTimeout, Result,
    Selection, UnixStream, Value, json, observe_at, poll, read_frame, thread, write_frame,
};

pub(super) const TIMEOUT: Duration = Duration::from_millis(200);

/// Copies the owner's answer into `report`; true when the terminal is closed.
/// The owner listens before its execution is admitted, so a missing endpoint
/// also means that the terminal closed.
pub(super) fn read(path: &Path, timeout: Duration, report: &mut Value) -> bool {
    let observed = match observe_at(path, &json!({"permission_mode": true}), timeout) {
        Ok(observed) => observed,
        Err(error) => return error.code == "terminal_missing",
    };
    if report["turn_observable"] == true
        && let Some(screen) = observed["screen"].as_str()
    {
        report["turn_state"] = json!(screen);
        if let Some(reason) = observed["reason"].as_str() {
            report["turn_state_reason"] = json!(reason);
        }
    }
    for field in [
        "permission_mode",
        "permission_mode_reason",
        "permission_mode_detail",
    ] {
        if let Some(value) = observed.get(field) {
            report[field] = value.clone();
        }
    }
    observed["closed"] == true
}

/// Answers only permission-mode observations until the protocol session drops
/// the returned stream. The socket never accepts terminal input or attachments.
pub(super) fn serve(listener: Listener, mode: &Selection) -> Result<UnixStream> {
    let (owner, closed) = UnixStream::pair()?;
    let mut report = json!({"relay": true});
    mode.extend(&mut report);
    let reply = serde_json::to_vec(&Ok::<_, super::Error>(report))?;
    let relay_refusal = serde_json::to_vec(&Err::<Value, _>(super::Error::new(
        "agent_capability",
        crate::features::agents::RELAY_OBSERVATION_HINT,
    )))?;
    thread::Builder::new().spawn(move || {
        let mut watched = [
            PollFd::new(closed.as_fd(), PollFlags::POLLIN),
            PollFd::new(listener.socket.as_fd(), PollFlags::POLLIN),
        ];
        loop {
            match poll(&mut watched, PollTimeout::NONE) {
                Ok(_)
                    if watched[0]
                        .revents()
                        .is_some_and(|events| !events.is_empty()) =>
                {
                    break;
                }
                Ok(_) => {}
                Err(Errno::EINTR) => continue,
                Err(_) => break,
            }
            if let Ok((stream, _)) = listener.socket.accept()
                && canonic_process_kit::endpoint::check_peer(&stream).is_ok()
            {
                let _ = answer(&stream, &reply, &relay_refusal);
            }
        }
    })?;
    Ok(owner)
}

/// Each read and write is bounded by `TIMEOUT`, not the whole frame: a
/// same-user peer that trickles a frame can hold this worker, and delay the
/// endpoint's removal after the session ends, until the frame limit. Only the
/// account's own processes pass the peer check, and they can already stop the
/// agent, so this protects nothing an absolute deadline would add.
fn answer(stream: &UnixStream, reply: &[u8], relay_refusal: &[u8]) -> Result<()> {
    stream.set_nonblocking(false)?;
    stream.set_read_timeout(Some(TIMEOUT))?;
    stream.set_write_timeout(Some(TIMEOUT))?;
    if let Some((OBSERVE, payload)) = read_frame(stream)? {
        let request = serde_json::from_slice::<Value>(&payload).unwrap_or(Value::Null);
        let response = if request["permission_mode"] == true {
            reply
        } else {
            relay_refusal
        };
        write_frame(stream, OBSERVE, response)?;
    }
    Ok(())
}
