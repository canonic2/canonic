//! Resolve ownership records, including pending writes and project migrations.
use super::OwnershipChange;
use crate::{Context, Error, Result, inputs::Inputs, storage};
use serde_json::Value;
use std::path::PathBuf;

/// The values an ownership record may own on disk: its desired side and,
/// while an interrupted publication is pending, its previous side.
pub(super) fn owned_sides(record: Option<&storage::Record>) -> impl Iterator<Item = &Value> {
    record
        .into_iter()
        .flat_map(|r| {
            [
                r.desired.as_ref(),
                r.previous.as_ref().filter(|_| r.pending),
            ]
        })
        .flatten()
}

pub(super) fn ledger(context: &Context, path: &std::path::Path) -> PathBuf {
    context
        .state
        .join(&context.product)
        .join(format!("{}.json", storage::identity(path)))
}

pub(super) struct LedgerState {
    /// The configuration path as stored in the record, relative for project ledgers.
    recorded_path: PathBuf,
    pub(super) path: PathBuf,
    pub(super) before: Option<String>,
    pub(super) legacy: Option<(PathBuf, String)>,
    pub(super) record: Option<storage::Record>,
}

impl LedgerState {
    /// The record a change publishes, keeping an interrupted publication pending,
    /// and how its desired value compares with the existing ownership record.
    pub(super) fn next_record(
        &self,
        context: &Context,
        previous: Option<Value>,
        desired: Option<Value>,
    ) -> (storage::Record, OwnershipChange) {
        let owned = self.record.as_ref();
        let ownership_change = match owned.filter(|record| record.desired == desired) {
            Some(record)
                if self.legacy.is_none() && !record.pending && record.previous == desired =>
            {
                OwnershipChange::Unchanged
            }
            Some(_) => OwnershipChange::Repair,
            None => OwnershipChange::Material,
        };
        let record = storage::Record {
            version: 1,
            path: self.recorded_path.clone(),
            product: context.product.clone(),
            previous,
            desired,
            pending: owned.is_some_and(|r| r.pending),
        };
        (record, ownership_change)
    }
}

pub(super) fn read_ledger(
    context: &Context,
    path: &std::path::Path,
    inputs: &Inputs,
    project_ledger_dir: Option<&str>,
) -> Result<LedgerState> {
    let (ledger_path, relative) = if let Some(dir) = project_ledger_dir
        && !context.home.starts_with(&context.root)
        && let Ok(relative) = path.strip_prefix(&context.root)
    {
        let file = context
            .root
            .join(dir)
            .join(&context.product)
            .join(format!("{}.json", storage::identity(relative)));
        (file, Some(relative))
    } else {
        (ledger(context, path), None)
    };
    let before = inputs.read(&ledger_path)?;
    // Probe the per-user record even beside a project record, so a migration
    // interrupted after the project record was written still retires it.
    let legacy = if relative.is_some() {
        let old = ledger(context, path);
        inputs.read(&old)?.map(|text| (old, text))
    } else {
        None
    };
    let record = ownership(
        context,
        path,
        before
            .as_deref()
            .or(legacy.as_ref().map(|(_, text)| text.as_str())),
        relative,
    )?;
    Ok(LedgerState {
        recorded_path: relative.unwrap_or(path).to_owned(),
        path: ledger_path,
        before,
        legacy,
        record,
    })
}

/// The product's ownership record for `path`, refusing one for another file.
pub(super) fn ownership(
    context: &Context,
    path: &std::path::Path,
    ledger: Option<&str>,
    relative: Option<&std::path::Path>,
) -> Result<Option<storage::Record>> {
    let Some(text) = ledger else {
        return Ok(None);
    };
    let mut record = serde_json::from_str::<storage::Record>(text)
        .map_err(|_| Error::invalid("Invalid setup ownership record; restore it before repair"))?;
    let recorded = relative.unwrap_or(path);
    let named = record.path == recorded || record.path == path;
    if record.version != 1 || !named || record.product != context.product {
        return Err(Error::Conflict("Mismatched setup ownership record".into()));
    }
    recorded.clone_into(&mut record.path);
    Ok(Some(record))
}

pub(super) fn saved_entry(
    context: &Context,
    path: &std::path::Path,
    inputs: &Inputs,
    project_ledger_dir: Option<&str>,
) -> Option<Value> {
    saved_record(context, path, inputs, project_ledger_dir)?.desired
}

pub(super) fn saved_record(
    context: &Context,
    path: &std::path::Path,
    inputs: &Inputs,
    project_ledger_dir: Option<&str>,
) -> Option<storage::Record> {
    read_ledger(context, path, inputs, project_ledger_dir)
        .ok()?
        .record
}
