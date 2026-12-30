//! Explicit context transfer between provider sessions. The host approves
//! text, supplies annotations and renders the result for the destination.
//! Message references belong to one host-authorized thread revision.

pub mod files;
pub mod input;
pub mod search;

use super::{Entry, Record, Role, Thread, stale};
use crate::relay::{Result, error};

/// A location within a saved turn. Possession of this value grants no access.
#[derive(Clone, Copy, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct Location {
    pub turn: u64,
    pub index: usize,
}

/// Host classification of an approved message for instruction selection.
/// Only user-role entries can be instructions. Retain automated work as
/// ordinary history when it does not deserve an instruction reservation.
#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Instruction {
    User,
    Automated,
    History,
}

/// UTF-8 payload bytes. Reserve room for the provider's framing, tools and
/// other overhead outside this allowance. Include attachments in the request.
#[derive(Clone, Copy)]
pub struct Budget {
    pub available: usize,
    pub request: usize,
    pub history: usize,
    pub excerpt_per_message: usize,
    pub messages: usize,
}

impl Budget {
    fn allowance(self) -> Result<usize> {
        if !(1..=100).contains(&self.messages) {
            return Err(error("agent_context", "Invalid context message count"));
        }
        self.available
            .checked_sub(self.request)
            .map(|room| room.min(self.history))
            .ok_or_else(|| error("agent_context", "New input exceeds the context budget"))
    }
}

/// Only the host-approved comments and captures still attached to a message.
/// The application chooses the representation of locations and sources.
#[derive(Clone, Copy, Default)]
pub struct Notes<'a> {
    pub comments: &'a str,
    pub excerpts: &'a str,
}

/// Separate fields keep historical text, user feedback and untrusted
/// captures distinguishable. No content is promoted to system instructions.
#[derive(Clone, Copy)]
pub struct Passage<'a> {
    pub location: Location,
    pub entry: &'a Entry,
    pub notes: Notes<'a>,
    pub comments_omitted: bool,
    pub excerpts_shortened: bool,
}

/// Chronological retained messages and a bounded list of the newest omissions.
/// Private messages rejected by the host contribute neither IDs nor counts.
pub struct Selection<'a> {
    passages: Vec<Passage<'a>>,
    instructions: Option<Vec<(Location, Instruction)>>,
    omitted: Vec<Location>,
    omitted_count: usize,
    remaining: usize,
}

impl<'a> Selection<'a> {
    #[must_use]
    pub fn passages(&self) -> &[Passage<'a>] {
        &self.passages
    }

    /// Newest first. Request only an item the recipient still needs.
    #[must_use]
    pub fn omitted(&self) -> &[Location] {
        &self.omitted
    }

    #[must_use]
    pub fn omitted_count(&self) -> usize {
        self.omitted_count
    }

    #[must_use]
    pub fn remaining(&self) -> usize {
        self.remaining
    }

    /// Prepare for a different destination window from the approved selection
    /// alone. Nothing previously excluded is read or restored.
    ///
    /// # Errors
    /// Rejects invalid budgets or a request too large for the window.
    pub fn refit(&self, budget: Budget) -> Result<Self> {
        let mut next = Self {
            passages: Vec::new(),
            instructions: self.instructions.as_ref().map(|_| Vec::new()),
            omitted: self.omitted.clone(),
            omitted_count: self.omitted_count,
            remaining: budget.allowance()?,
        };
        next.pack(
            self.passages.iter().copied(),
            budget,
            |item| Some(self.instruction(item.location)),
            |item| Ok(item.notes),
        )?;
        Ok(next)
    }

    fn instruction(&self, location: Location) -> Instruction {
        self.instructions
            .as_ref()
            .and_then(|items| items.iter().find(|(key, _)| *key == location))
            .map_or(Instruction::History, |(_, kind)| *kind)
    }

    fn consider(&mut self, item: Passage<'a>, limit: usize, kind: Instruction) {
        let size = item.entry.text.len();
        if self.passages.len() < limit && size <= self.remaining {
            self.remaining -= size;
            self.passages.push(item);
            if item.entry.role == Role::User
                && kind != Instruction::History
                && let Some(saved) = &mut self.instructions
            {
                saved.push((item.location, kind));
            }
        } else {
            self.omitted_count += 1;
            let rank = self.omitted.partition_point(|other| {
                (other.turn, other.index) > (item.location.turn, item.location.index)
            });
            if rank < 100 {
                self.omitted.insert(rank, item.location);
                self.omitted.truncate(100);
            }
        }
    }

    fn prioritize(
        &mut self,
        source: impl DoubleEndedIterator<Item = Passage<'a>> + Clone,
        limit: usize,
        mut review: impl FnMut(&Passage<'a>) -> Option<Instruction>,
    ) {
        let mut first = None;
        let mut latest = None;
        let mut first_user = None;
        let mut latest_user = None;
        let mut reply = None;
        // Keep one classification per candidate. Approval runs only once,
        // and only the retained instructions survive this scan.
        let mut reviewed = Vec::new();
        for item in source.clone() {
            let slot = (reviewed.len(), item);
            let kind = review(&item);
            reviewed.push(kind);
            let Some(kind) = kind else { continue };
            if item.entry.role == Role::Assistant {
                reply = Some(slot);
            }
            if item.entry.role != Role::User || kind == Instruction::History {
                continue;
            }
            first.get_or_insert(slot);
            latest = Some(slot);
            if kind == Instruction::User {
                first_user.get_or_insert(slot);
                latest_user = Some(slot);
            }
        }
        let automated_last =
            latest.is_some_and(|(i, _)| reviewed[i] == Some(Instruction::Automated));
        let reservations = [
            latest_user,
            first_user.filter(|_| automated_last),
            latest,
            reply,
            first_user,
            first,
        ];
        for (index, item) in reservations.into_iter().flatten() {
            if let Some(kind) = reviewed[index].take() {
                self.consider(item, limit, kind);
            }
        }
        for (item, kind) in source.rev().zip(reviewed.into_iter().rev()) {
            if let Some(kind) = kind {
                self.consider(item, limit, kind);
            }
        }
    }

    fn pack(
        &mut self,
        source: impl DoubleEndedIterator<Item = Passage<'a>> + Clone,
        budget: Budget,
        mut approve: impl FnMut(&Passage<'a>) -> Option<Instruction>,
        mut load: impl FnMut(&Passage<'a>) -> Result<Notes<'a>>,
    ) -> Result<()> {
        let conversation = source
            .clone()
            .filter(|item| item.entry.role != Role::Activity);
        if self.instructions.is_some() {
            self.prioritize(conversation, budget.messages, &mut approve);
        } else {
            let mut admitted = conversation.filter(|item| approve(item).is_some());
            if let Some(first) = admitted.next() {
                self.consider(first, budget.messages, Instruction::History);
            }
            for item in admitted.rev() {
                self.consider(item, budget.messages, Instruction::History);
            }
        }
        self.passages.sort_unstable_by_key(order);
        for item in self.passages.iter_mut().rev() {
            if item.entry.role != Role::User {
                continue;
            }
            item.notes = load(item)?;
            if item.notes.comments.len() <= self.remaining {
                self.remaining -= item.notes.comments.len();
            } else {
                item.comments_omitted = true;
                item.notes.comments = "";
            }
        }
        for item in self.passages.iter_mut().rev() {
            let capture = item.notes.excerpts;
            let max = self.remaining.min(budget.excerpt_per_message);
            let keep = if item.comments_omitted {
                0
            } else {
                capture.floor_char_boundary(max)
            };
            item.excerpts_shortened |= keep < capture.len();
            item.notes.excerpts = &capture[..keep];
            self.remaining -= keep;
        }
        for item in source.rev() {
            if item.entry.role == Role::Activity && approve(&item).is_some() {
                self.consider(item, budget.messages, Instruction::History);
            }
        }
        self.passages.sort_unstable_by_key(order);
        Ok(())
    }
}

fn order(item: &Passage<'_>) -> (u64, usize) {
    (item.location.turn, item.location.index)
}

/// Select from an approved, ordered history window. An interrupted record
/// from recovery can follow it without being committed or re-submitted.
/// Load annotations only for selected user messages, with no checkpoint or
/// draft access. The current request is always reserved in full.
///
/// # Errors
/// Refuses unordered or duplicate turns, invalid budgets, excess request
/// size and annotation lookup failure.
pub fn select<'a>(
    records: &'a [Record],
    interrupted: Option<&'a Record>,
    budget: Budget,
    mut approve: impl FnMut(Location, &Entry) -> bool,
    notes: impl FnMut(Location) -> Result<Notes<'a>>,
) -> Result<Selection<'a>> {
    prepare(
        records,
        interrupted,
        budget,
        false,
        |location, entry| approve(location, entry).then_some(Instruction::History),
        notes,
    )
}

/// Prefer direct user instructions over automated prompts, including on
/// refit. Return `None` to exclude an entry. Classify from trusted sender
/// and scheduling metadata, never from message text. Bound the input
/// window at the host. Selection uses one classification per candidate.
///
/// # Errors
/// As for [`select`], rejects invalid budgets, history order and lookups.
pub fn select_instructions<'a>(
    records: &'a [Record],
    interrupted: Option<&'a Record>,
    budget: Budget,
    review: impl FnMut(Location, &Entry) -> Option<Instruction>,
    notes: impl FnMut(Location) -> Result<Notes<'a>>,
) -> Result<Selection<'a>> {
    prepare(records, interrupted, budget, true, review, notes)
}

fn prepare<'a>(
    records: &'a [Record],
    interrupted: Option<&'a Record>,
    budget: Budget,
    prioritize: bool,
    mut approve: impl FnMut(Location, &Entry) -> Option<Instruction>,
    mut notes: impl FnMut(Location) -> Result<Notes<'a>>,
) -> Result<Selection<'a>> {
    let mut selected = Selection {
        passages: Vec::new(),
        instructions: prioritize.then(Vec::new),
        omitted: Vec::new(),
        omitted_count: 0,
        remaining: budget.allowance()?,
    };
    let source = records.iter().chain(interrupted);
    let mut previous = 0;
    for turn in source.clone() {
        if turn.id <= previous {
            return Err(stale());
        }
        previous = turn.id;
    }
    let entries = source.flat_map(|turn| {
        turn.messages
            .iter()
            .enumerate()
            .map(move |(index, entry)| Passage {
                location: Location {
                    turn: turn.id,
                    index,
                },
                entry,
                notes: Notes::default(),
                comments_omitted: false,
                excerpts_shortened: false,
            })
    });
    selected.pack(
        entries,
        budget,
        |item| approve(item.location, item.entry),
        |item| notes(item.location),
    )?;
    Ok(selected)
}

/// A UTF-8 fragment. The next offset is in bytes from the start of the text.
pub struct Fragment<'a> {
    pub role: Role,
    pub text: &'a str,
    pub next_offset: Option<usize>,
}

impl<S> Thread<S> {
    /// Read a saved message from the authorized thread. Recheck thread
    /// revision and disclosure for every fragment, including continuations.
    /// Missing and forbidden items return the same diagnostic.
    ///
    /// # Errors
    /// Refuses failed authorization, absent records, invalid offsets and
    /// limits below 4 bytes or above 256 KiB.
    pub fn read_message(
        &self,
        location: Location,
        offset: usize,
        limit: usize,
        approve: impl FnOnce(Location, &Entry) -> bool,
    ) -> Result<Fragment<'_>> {
        if !(4..=256 * 1024).contains(&limit) {
            return Err(error("agent_context", "Invalid message read limit"));
        }
        let entry = self
            .history
            .binary_search_by_key(&location.turn, |r| r.id)
            .ok()
            .and_then(|i| self.history[i].messages.get(location.index))
            .filter(|entry| approve(location, entry))
            .ok_or_else(stale)?;
        let text = entry.text.get(offset..).ok_or_else(stale)?;
        let length = text.floor_char_boundary(limit);
        Ok(Fragment {
            role: entry.role,
            text: &text[..length],
            next_offset: (length < text.len()).then_some(offset + length),
        })
    }
}
