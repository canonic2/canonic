//! The private worker accepts only inspection assignments from its exact owner.
use super::{
    BUDGET, FRAME, Message, POLL, RESIDENT, Result, WIRE, catalog_digest, eligible, receive, send,
    wire_error,
};
use crate::{mcp, review};
use canonic_mcp_kit::{
    Control,
    stdio::{Handler, Outcome, Request},
    worker::wire::{self, Assignment, Call, Decoder, Reply},
};
use canonic_supervisor_kit::{
    endpoint::{self, Root},
    frame::Channel,
};
use std::{
    path::Path,
    sync::{Arc, mpsc},
    time::{Duration, Instant},
};

#[cfg(all(test, unix))]
pub(crate) fn test_update_exchange(
    server: &mcp::Server,
    review: &review::Context,
    context: &canonic_mcp_kit::stdio::Context,
    reference: Option<&str>,
    disconnect: impl FnOnce() -> bool,
) -> std::result::Result<review::mcp::PackUpdatePlan, serde_json::Value> {
    server.pack_update_worker.capture(
        review,
        reference,
        context,
        |request| test_exchange(server, review, context, &request, disconnect()).map(Some),
        || true,
    )
}

#[cfg(all(test, unix))]
fn test_exchange(
    server: &mcp::Server,
    review: &review::Context,
    context: &canonic_mcp_kit::stdio::Context,
    request: &Request,
    disconnect: bool,
) -> Result<Message> {
    let assignment = Assignment {
        frontend: "test-frontend".into(),
        worker: "test-worker".into(),
        sequence: 1,
    };
    let call = Call::new(assignment, request, context).map_err(wire_error)?;
    let catalog = mcp::catalog(super::catalog_agent(review))?;
    let options = mcp::project_options(&mcp::options(None), String::new())?;
    let decoder = Decoder::new(Arc::new(catalog), options.session)?;
    let (resident, worker) = canonic_supervisor_kit::net::Stream::pair()?;
    let mut resident = Channel::new(resident, FRAME)?;
    let mut worker = Channel::new(worker, FRAME)?;
    std::thread::scope(|scope| {
        let task = scope.spawn(move || -> Result<()> {
            let until = Instant::now() + BUDGET;
            let Message::Execute { call, project } = wire::receive(&mut worker, FRAME, until)?
            else {
                return Err("expected worker assignment".into());
            };
            if disconnect {
                // Returning drops the worker's end after it took the assignment.
                return Ok(());
            }
            execute(&mut worker, server, &decoder, &call, project.as_deref())
        });
        // The resident side is the production exchange loop.
        let reply = super::exchange(&mut resident, call, Some(review), context);
        task.join().expect("worker thread panicked")?;
        reply
    })
}

pub(super) fn run(path: &Path, parent: u32) -> Result<()> {
    let until = Instant::now() + BUDGET;
    let root = Root::explicit(path)?;
    let stream = endpoint::connect(&root, false, BUDGET)?;
    if parent == 0 || endpoint::peer_pid(&stream)? != parent {
        return Err("worker owner identity differs".into());
    }
    let mut channel = Channel::new(stream, FRAME)?;
    let Message::Start(boot) = wire::receive(&mut channel, FRAME, until)? else {
        return Err("missing worker bootstrap".into());
    };
    if let Some(config) = &boot.config {
        crate::layout::bind(config, crate::layout::Base::Project);
    }
    // Bootstrap trusts the already enrolled resident context. In particular,
    // candidate preparation never runs CLI enrollment or refreshes host forms.
    let mut review = review::Context::new(boot.project_id, boot.project, "mcp");
    review.agent = boot.agent;
    review.declared_agent = boot.declared_agent;
    review.confirmed_mcp_forms = boot.reviewed_forms;
    review.session_id = boot.session_id;
    review.tool_use_id = boot.tool_use_id;
    let server = mcp::Server::for_review(review)?;
    let review = server.review();
    let catalog = mcp::catalog(super::catalog_agent(&review))?;
    let options = mcp::project_options(&mcp::options(None), String::new())?;
    let digest = catalog_digest(&catalog)?;
    let decoder = Decoder::new(Arc::new(catalog), options.session)?;
    send(
        &mut channel,
        &Message::Ready {
            build: env!("CARGO_PKG_VERSION").into(),
            resident: RESIDENT.into(),
            wire: WIRE,
            catalog: digest,
        },
        until,
    )?;
    let mut active = false;
    let mut fenced = false;
    let mut sequence = 0;
    loop {
        let Some(message) = receive(&mut channel)? else {
            std::thread::sleep(Duration::from_millis(20));
            continue;
        };
        match message {
            Message::Prepare if !active && !fenced => {}
            Message::Activate if !fenced && !active => active = true,
            Message::Fence if active => {
                active = false;
                fenced = true;
            }
            Message::Execute { call, project } if active && call.assignment.sequence > sequence => {
                call.check(&boot.frontend, &boot.worker)
                    .map_err(wire_error)?;
                sequence = call.assignment.sequence;
                execute(&mut channel, &server, &decoder, &call, project.as_deref())?;
                continue;
            }
            // A cancellation can cross the terminal reply on the full-duplex channel.
            Message::Cancel(assignment)
                if assignment.sequence == sequence
                    && assignment.frontend == boot.frontend
                    && assignment.worker == boot.worker =>
            {
                continue;
            }
            _ => return Err("unexpected worker control".into()),
        }
        send(&mut channel, &Message::Ack, Instant::now() + BUDGET)?;
    }
}

fn execute(
    channel: &mut Channel,
    server: &mcp::Server,
    decoder: &Decoder,
    call: &Call,
    project: Option<&str>,
) -> Result<()> {
    let assignment = &call.assignment;
    let control = Arc::new(
        call.remaining_ms
            .map_or_else(Control::without_deadline, |ms| {
                Control::until(Instant::now() + Duration::from_millis(ms))
            }),
    );
    let (progress, updates) = mpsc::sync_channel(16);
    let stages = progress.clone();
    let progress_assignment = assignment.clone();
    let sink: wire::ProgressSink = Arc::new(move |count, total, message| {
        if message.is_some_and(|text| text.len() > 4096) {
            return false;
        }
        progress
            .try_send(Message::Progress {
                assignment: progress_assignment.clone(),
                count,
                total,
                message: message.map(str::to_owned),
            })
            .is_ok()
    });
    let (request, context) = call
        .restore(assignment, decoder, control.clone(), Some(sink))
        .map_err(wire_error)?;
    let capture = match (&request, project) {
        (Request::Tool(tool), Some(project)) if tool.name == "pack_update" => Some((
            project,
            tool.arguments["reference"].as_str().map(str::to_owned),
        )),
        _ if project.is_none() && eligible(&request) => None,
        _ => return Err("assignment belongs to the resident Shield MCP server".into()),
    };
    std::thread::scope(|scope| {
        let (finished, reply) = mpsc::sync_channel(1);
        scope.spawn(move || {
            let result = if let Some((project, reference)) = capture {
                let mut review = server.review_for_request(&context);
                let review = Arc::make_mut(&mut review);
                let progress_assignment = assignment.clone();
                review.progress = review::progress::Progress::new(move |_, stage| {
                    let _ = stages.try_send(Message::UpdateProgress {
                        assignment: progress_assignment.clone(),
                        stage,
                    });
                });
                // The exact owner supplies the currently enrolled epoch. The
                // capture checks this epoch against the project's live state.
                review.project_id = project.into();
                let plan = if context.check().is_err() {
                    Err(review::mcp::question_error(
                        review,
                        &review::Error::Cancelled,
                    ))
                } else {
                    review::mcp::capture_pack_update(review, reference.as_deref()).map(Box::new)
                };
                Ok(Message::UpdatePlan {
                    assignment: assignment.clone(),
                    plan,
                })
            } else {
                let outcome = server.call(request, &context);
                match outcome {
                    Outcome::Tool(_) => {
                        Reply::terminal(assignment.clone(), &outcome, FRAME).map(Message::Reply)
                    }
                    _ => Err(super::rpc("unexpected worker outcome")),
                }
            };
            let _ = finished.send(result);
        });
        let exchange = forward(channel, assignment, &control, &reply, &updates);
        if exchange.is_err() {
            control.cancel();
            // This worker has no approval, task, or mutation authority. A lost
            // owner must not leave a detached inspection process behind.
            std::process::exit(1);
        }
        exchange
    })
}

fn forward(
    channel: &mut Channel,
    assignment: &Assignment,
    control: &Control,
    reply: &mpsc::Receiver<std::result::Result<Message, canonic_mcp_kit::RpcError>>,
    updates: &mpsc::Receiver<Message>,
) -> Result<()> {
    loop {
        match reply.try_recv() {
            Ok(reply) => {
                let until = Instant::now() + BUDGET;
                for update in updates.try_iter().take(16) {
                    send(channel, &update, until)?;
                }
                let reply = reply.map_err(wire_error)?;
                return match wire::encode(&reply, FRAME) {
                    Ok(bytes) => Ok(channel.send(&bytes, until)?),
                    Err(canonic_mcp_kit::json::EncodeError::TooLarge { .. })
                        if matches!(reply, Message::UpdatePlan { plan: Ok(_), .. }) =>
                    {
                        send(
                            channel,
                            &Message::UpdatePlanTooLarge(assignment.clone()),
                            until,
                        )
                    }
                    Err(error) => Err(error.into()),
                };
            }
            Err(mpsc::TryRecvError::Disconnected) => {
                return Err("worker inspection panicked".into());
            }
            Err(mpsc::TryRecvError::Empty) => {}
        }
        match receive(channel)? {
            Some(Message::Cancel(observed)) if observed == *assignment => control.cancel(),
            Some(_) => return Err("foreign worker command during inspection".into()),
            None => {}
        }
        if let Ok(update) = updates.try_recv() {
            send(channel, &update, Instant::now() + BUDGET)?;
        }
        std::thread::sleep(POLL);
    }
}
