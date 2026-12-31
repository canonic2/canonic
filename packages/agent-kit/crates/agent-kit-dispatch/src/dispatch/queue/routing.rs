//! Optional routing for a host that supports active steering and queued work.
//! The caller chooses the command interpretation and whether it is authorized.
use super::{Hold, Item, Schedule, Thread, busy, stale};
use crate::{
    dispatch::{Binding, Draft},
    relay::Result,
};
use serde::{Deserialize, Serialize};

/// Unique to one promotion of one scheduled draft. Retain this receipt
/// with the exact draft revision, provider request and delivery evidence.
#[derive(Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Offer {
    turn: u64,
    draft: u64,
    pub(super) ticket: [u8; 16],
}

impl Offer {
    #[must_use]
    pub fn turn(self) -> u64 {
        self.turn
    }

    #[must_use]
    pub fn draft(self) -> u64 {
        self.draft
    }

    pub(super) fn matches(self, draft: u64, turn: u64) -> bool {
        self.draft == draft && self.turn != 0 && self.turn == turn
    }
}

/// Leave an uncertain offer pending until the host reconciles delivery.
#[derive(Clone, Copy)]
pub enum Outcome {
    Delivered,
    Declined,
}

/// Host admission for a separate turn when a requested steer misses.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Fallback {
    /// Preserve the selected draft's hold and queue position.
    Preserve,
    /// Authorize a new turn for this draft only, ahead of other drafts.
    Release,
}

/// Explicit request for the host's next action.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Intent {
    Queue,
    Automatic,
    Steer,
    Restart,
    /// May join a live turn only if no tool or request can be interrupted.
    Unattended,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Route {
    Start,
    Queue,
    Steer,
    /// Stop and reconcile the previous attempt, then begin a separate turn.
    Restart,
    Unsupported,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Steering {
    Disabled,
    Text,
    TextAndAttachments,
    InterruptsTools,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Phase {
    Idle,
    Starting,
    Running,
    WaitingOnRequest,
    Maintenance,
    Finishing,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Goal {
    Show,
    Set,
    Clear,
    Pause,
    Resume,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Message {
    Prompt,
    /// A provider command requiring a separate turn.
    Command,
    Goal(Goal),
}

/// Host-supplied state for a single current attempt. A provider can
/// support interruption without supporting an automatic restart.
#[derive(Clone, Copy)]
pub struct Context {
    pub phase: Phase,
    pub steering: Steering,
    pub restart: bool,
    pub prefer_queue: bool,
    pub goal_active: bool,
}

impl Schedule {
    /// Route against the local stop decision even if the provider still
    /// reports a running turn. Recheck any admission before the write.
    #[must_use]
    pub fn route_for<S>(
        &self,
        thread: &Thread<S>,
        context: Context,
        intent: Intent,
        message: Message,
        same_selection: bool,
        attachments: bool,
    ) -> Route {
        if self.archive.is_some() || thread.archive.is_some() {
            return Route::Unsupported;
        }
        if thread.active.is_none() != (context.phase == Phase::Idle)
            || thread.active.as_ref().is_some_and(|active| active.stopping)
        {
            return Route::Queue;
        }
        self.route(context, intent, message, same_selection, attachments)
    }

    /// Inspect the current schedule before delivery. A route never starts
    /// a process or changes the queue. Use an explicit release for held work.
    #[must_use]
    pub fn route(
        &self,
        context: Context,
        intent: Intent,
        message: Message,
        same_selection: bool,
        attachments: bool,
    ) -> Route {
        if self.archive.is_some() {
            return Route::Unsupported;
        }
        if self.pending.is_some()
            || self.compact.is_some()
            || self.limit.is_some()
            || (context.phase == Phase::Idle && self.offering())
            || intent == Intent::Queue
            || (intent == Intent::Unattended && self.items.iter().any(|item| item.held()))
        {
            return Route::Queue;
        }
        if context.phase == Phase::Idle {
            return Route::Start;
        }
        if matches!(context.phase, Phase::Maintenance | Phase::Finishing) {
            return Route::Queue;
        }
        if let Message::Goal(goal) = message {
            let interrupt = match goal {
                Goal::Set | Goal::Resume => true,
                Goal::Pause | Goal::Clear => context.goal_active,
                Goal::Show => false,
            };
            return if interrupt && context.restart && intent != Intent::Unattended {
                Route::Restart
            } else {
                Route::Queue
            };
        }
        if message == Message::Command {
            return Route::Queue;
        }
        if intent == Intent::Restart {
            return if context.restart {
                Route::Restart
            } else {
                Route::Unsupported
            };
        }
        if context.phase != Phase::Running {
            return Route::Queue;
        }
        let steer = match context.steering {
            Steering::Disabled => false,
            Steering::Text => !attachments,
            Steering::TextAndAttachments => true,
            Steering::InterruptsTools => intent != Intent::Unattended,
        };
        if steer && same_selection {
            return Route::Steer;
        }
        if intent == Intent::Unattended || context.prefer_queue && intent == Intent::Automatic {
            return Route::Queue;
        }
        if context.restart {
            return Route::Restart;
        }
        Route::Queue
    }

    /// Claim a specific ready draft for one active turn. Resolve and
    /// authorize it under the same host lock used to check the route.
    /// Commit the claim before writing. Use `Thread::record` after success.
    ///
    /// # Errors
    /// Rejects stale attempts, holds, unresolved rewinds, usage limits,
    /// changed bindings and raw queue entries. Failures leave the draft queued.
    pub fn claim_steer<S>(
        &mut self,
        thread: &Thread<S>,
        turn: u64,
        id: u64,
        resolve: impl FnOnce(Item) -> Result<(Binding, Draft)>,
    ) -> Result<Draft> {
        let (index, draft) = self.resolve_offer(thread, turn, id, false, resolve)?;
        self.items.remove(index);
        Ok(draft)
    }

    pub(super) fn offering(&self) -> bool {
        self.items.iter().any(|item| item.offer.is_some())
    }

    /// Reserve a draft in place. Persist the reservation before writing.
    /// Other drafts can be promoted and settled independently. Hide items
    /// with an offer from the visible queue until their outcome is known.
    ///
    /// # Errors
    /// Applies the checks of [`Self::claim_steer`] and requires a fresh
    /// receipt from the OS. Errors preserve order.
    pub fn offer_steer<S>(
        &mut self,
        thread: &Thread<S>,
        turn: u64,
        id: u64,
        resolve: impl FnOnce(Item) -> Result<(Binding, Draft)>,
    ) -> Result<(Offer, Draft)> {
        let (index, draft) = self.resolve_offer(thread, turn, id, false, resolve)?;
        let offer = Self::receipt(turn, id)?;
        self.items[index].offer = Some(offer);
        Ok((offer, draft))
    }

    fn receipt(turn: u64, id: u64) -> Result<Offer> {
        let mut ticket = [0; 16];
        getrandom::fill(&mut ticket)
            .map_err(|_| crate::relay::error("agent_receipt", "Cannot issue steer receipt"))?;
        Ok(Offer {
            turn,
            draft: id,
            ticket,
        })
    }

    /// Explicitly offer a ready or paused draft. The host separately
    /// authorizes steering and decides if a new turn may start on a miss.
    /// When the provider has finished but its attempt is still live, apply
    /// just the fallback and return `None`. Persist before sending. Reconcile
    /// the receipt with [`Self::settle_steer`] even after the turn ends.
    ///
    /// # Errors
    /// On an unsupported phase, stale binding, pending stop, unavailable
    /// draft or failed admission, leave all positions and holds unchanged.
    pub fn promote_steer<S>(
        &mut self,
        thread: &Thread<S>,
        turn: u64,
        id: u64,
        phase: Phase,
        fallback: Fallback,
        resolve: impl FnOnce(Item) -> Result<(Binding, Draft)>,
    ) -> Result<Option<(Offer, Draft)>> {
        if !matches!(phase, Phase::Running | Phase::Finishing) {
            return Err(busy());
        }
        let (index, draft) = self.resolve_offer(thread, turn, id, true, resolve)?;
        let offer = (phase == Phase::Running)
            .then(|| Self::receipt(turn, id))
            .transpose()?;
        let target = if fallback == Fallback::Release {
            self.send_one(id)?;
            0
        } else {
            index
        };
        self.items[target].offer = offer;
        Ok(offer.map(|key| (key, draft)))
    }

    /// Confirm delivery and remove the draft, or restore a confirmed
    /// refusal at its reserved position. Neither decision releases a stop.
    ///
    /// # Errors
    /// Rejects another queue, an archived reservation or a stale reply.
    pub fn settle_steer(&mut self, offer: Offer, outcome: Outcome) -> Result<()> {
        let index = self
            .items
            .iter()
            .position(|item| item.offer == Some(offer))
            .ok_or_else(stale)?;
        match outcome {
            Outcome::Delivered => {
                self.items.remove(index);
            }
            Outcome::Declined => self.items[index].offer = None,
        }
        Ok(())
    }

    fn resolve_offer<S>(
        &self,
        thread: &Thread<S>,
        turn: u64,
        id: u64,
        allow_paused: bool,
        resolve: impl FnOnce(Item) -> Result<(Binding, Draft)>,
    ) -> Result<(usize, Draft)> {
        if self.pending.is_some()
            || self.compact.is_some()
            || self.limit.is_some()
            || !thread.queue.is_empty()
        {
            return Err(busy());
        }
        let active = thread.writable(turn)?;
        let index = self
            .items
            .iter()
            .position(|item| {
                item.id == id
                    && item.offer.is_none()
                    && (item.hold == Hold::Ready || allow_paused && item.hold == Hold::Paused)
            })
            .ok_or_else(stale)?;
        let (binding, draft) = resolve(self.items[index])?;
        if active.binding != binding {
            return Err(stale());
        }
        Ok((index, draft))
    }
}
