//! Explicit choice of the thread details a client needs on this page.
use super::{Audience, Error, Value, unset};

/// Use First for an initial read, including afterPosition -1.
#[derive(Clone, Copy)]
pub enum Window {
    First,
    Item,
    After,
    Before(u64),
}

/// Project a host-authorized T3 read page. External readers retain all
/// fields. Agents keep full details on initial and final forward pages,
/// including live status on catch-up. Cursors and offsets stay intact.
///
/// # Errors
/// Refuses malformed agent pages, missing IDs and a mismatched target.
pub fn read(
    audience: Audience,
    thread: &str,
    window: Window,
    mut page: Value,
) -> Result<Value, Error> {
    if thread.is_empty() || page["thread"]["threadId"] != thread {
        return Err(Error::Invalid);
    }
    if audience == Audience::External {
        return Ok(page);
    }
    let later = match window {
        Window::First => false,
        Window::Item => true,
        Window::After => page["hasMore"].as_bool().ok_or(Error::Invalid)?,
        Window::Before(position) => position < page["thread"]["itemCount"].as_u64().unwrap_or(0),
    };
    if !page["thread"]["title"].is_string() {
        return Err(Error::Invalid);
    }
    if later {
        page["thread"]
            .as_object_mut()
            .ok_or(Error::Invalid)?
            .retain(|key, _| matches!(key.as_str(), "threadId" | "title" | "link"));
    }
    for item in page["items"].as_array_mut().ok_or(Error::Invalid)? {
        let command = ["commandInput", "commandOutput"]
            .iter()
            .any(|key| item[*key].as_str().is_some_and(|s| !s.is_empty()));
        item.as_object_mut()
            .ok_or(Error::Invalid)?
            .retain(|key, value| match key.as_str() {
                "visibility" => value != "local",
                "sourceThreadId" => value != thread,
                "status" => value != "completed",
                "text" => !command,
                "messageId" | "createdBy" | "creationSource" | "title" | "textTruncated" => {
                    !unset(value)
                }
                _ => true,
            });
    }
    Ok(page)
}
