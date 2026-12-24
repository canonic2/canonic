//! Optional account grouping for a single trusted view of quota reports.
//! Only supply permissioned identity evidence. Never pass a credential.
use super::{Error, Key, Row, Target, valid};
use std::collections::{BTreeMap, BTreeSet};

#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum Origin<'a> {
    Native(Target<'a>),
    Gateway {
        source: Target<'a>,
        account: &'a str,
    },
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Credits {
    BalanceOnly,
    /// The source also reported a specific next credit.
    Available,
}

#[derive(Clone, Copy)]
pub enum Observation {
    Read {
        checked_ms: i64,
        has_plan: bool,
        credits: Option<Credits>,
    },
    ProbeFailed,
    Unavailable,
}

/// Include every enabled login, including workspaces without a reading.
/// Use evidence only after checking its issuer. Omit it to keep a
/// login local to the instance or gateway account.
#[derive(Clone, Copy)]
pub struct Report<'a> {
    pub driver: &'a str,
    pub origin: Origin<'a>,
    pub workspace: Option<&'a str>,
    pub email: Option<&'a str>,
    /// A host-approved opaque account reference, used only without email.
    pub fingerprint: Option<&'a str>,
    pub observation: Observation,
}

/// Indices into the exact input slice, valid only for this rendering.
/// A route is a suggestion for review. It never authorizes redemption.
pub struct Selection {
    pub readings: Vec<usize>,
    pub limits: usize,
    pub plan: Option<usize>,
    pub balance: Option<usize>,
    pub route: Option<usize>,
}

#[derive(Default)]
pub struct View {
    pub accounts: Vec<Selection>,
    /// First failed gateway probe per account without any visible reading.
    pub failed: Vec<usize>,
}

#[derive(PartialEq, Eq, PartialOrd, Ord)]
enum Principal<'a> {
    Email(String),
    Opaque(&'a str),
}

#[derive(PartialEq, Eq, PartialOrd, Ord)]
enum Account<'a> {
    Login(Principal<'a>, Option<&'a str>),
    Native(Target<'a>, Option<&'a str>),
    Gateway(Key<'a>, &'a str, Option<&'a str>),
}

impl<'a> Report<'a> {
    fn principal(&self) -> Result<Option<Principal<'a>>, Error> {
        if !valid(self.driver) || self.workspace.is_some_and(|s| !valid(s)) {
            return Err(Error::Invalid);
        }
        if let Some(email) = self.email.map(str::trim).filter(|s| !s.is_empty()) {
            if !valid(email) {
                return Err(Error::Invalid);
            }
            Ok(Some(Principal::Email(email.to_lowercase())))
        } else if let Some(key) = self.fingerprint {
            if !valid(key) {
                return Err(Error::Invalid);
            }
            Ok(Some(Principal::Opaque(key)))
        } else {
            Ok(None)
        }
    }

    fn fallback(&self, gateways: &BTreeMap<Target<'a>, Key<'a>>) -> Result<Account<'a>, Error> {
        match self.origin {
            Origin::Native(target) if valid(target.environment) && valid(target.id) => {
                Ok(Account::Native(target, self.workspace))
            }
            Origin::Gateway { source, account } if valid(account) => {
                let key = gateways.get(&source).ok_or(Error::Invalid)?;
                Ok(Account::Gateway(*key, account, self.workspace))
            }
            _ => Err(Error::Invalid),
        }
    }
}

#[derive(Default)]
struct Group {
    readings: Vec<usize>,
    failed: Option<usize>,
}

impl Group {
    fn select(self, reports: &[Report<'_>], view: &mut View) {
        // Compare each field against its own clock. Retain the first
        // occurrence on ties, including equal clocks across machines.
        let newest = |eligible: fn(Origin<'_>, bool, Option<Credits>) -> bool| {
            self.readings
                .iter()
                .copied()
                .filter_map(|index| {
                    let report = reports[index];
                    let Observation::Read {
                        checked_ms,
                        has_plan,
                        credits,
                    } = report.observation
                    else {
                        return None;
                    };
                    eligible(report.origin, has_plan, credits)
                        .then_some((checked_ms, std::cmp::Reverse(index)))
                })
                .max()
                .map(|(_, index)| index.0)
        };
        let Some(limits) = newest(|_, _, _| true) else {
            view.failed.extend(self.failed);
            return;
        };
        let plan = newest(|_, plan, _| plan);
        let balance = newest(|_, _, credits| credits.is_some());
        let gateway = newest(|origin, _, credits| {
            matches!(origin, Origin::Gateway { .. }) && credits == Some(Credits::Available)
        });
        // A newer empty balance suppresses a native route if it came
        // from a gateway that does not offer a credit.
        let route = gateway.or_else(|| match balance {
            Some(index) => matches!(reports[index].origin, Origin::Native(_)).then_some(index),
            None => newest(|origin, _, _| matches!(origin, Origin::Native(_))),
        });
        view.accounts.push(Selection {
            readings: self.readings,
            limits,
            plan,
            balance,
            route,
        });
    }
}

/// Resolve a native or gateway login within one driver and workspace.
/// Unscoped evidence joins a known workspace only when it is unique.
/// Use the same source grouping as the settings view. Rebuild the view
/// whenever any report or configuration changes.
///
/// # Errors
/// Rejects unknown, disabled or stale gateway bindings, invalid IDs,
/// duplicate source settings and duplicate reports for a login.
pub fn collect<'a>(rows: &[Row<'a>], reports: &[Report<'a>]) -> Result<View, Error> {
    let mut gateways = BTreeMap::new();
    for row in rows {
        for (target, enabled) in row.members() {
            if enabled && gateways.insert(target, row.key).is_some() {
                return Err(Error::Duplicate);
            }
        }
    }
    let mut workspaces = BTreeMap::<_, BTreeSet<_>>::new();
    for report in reports {
        if let (Some(identity), Some(workspace)) = (report.principal()?, report.workspace) {
            workspaces
                .entry((report.driver, identity))
                .or_default()
                .insert(workspace);
        }
    }
    let mut seen = BTreeSet::new();
    let mut groups = BTreeMap::<_, Group>::new();
    for (index, report) in reports.iter().enumerate() {
        if !seen.insert((report.driver, report.origin, report.workspace)) {
            return Err(Error::Duplicate);
        }
        let fallback = report.fallback(&gateways)?;
        let account = if let Some(principal) = report.principal()? {
            let key = (report.driver, principal);
            match (report.workspace, workspaces.get(&key)) {
                (None, Some(known)) if known.len() > 1 => fallback,
                (None, Some(known)) => Account::Login(key.1, known.first().copied()),
                (workspace, _) => Account::Login(key.1, workspace),
            }
        } else {
            fallback
        };
        let group = groups.entry((report.driver, account)).or_default();
        match report.observation {
            Observation::Read { .. } => group.readings.push(index),
            Observation::ProbeFailed if matches!(report.origin, Origin::Gateway { .. }) => {
                group.failed.get_or_insert(index);
            }
            _ => {}
        }
    }
    let mut view = View::default();
    for group in groups.into_values() {
        group.select(reports, &mut view);
    }
    view.accounts.sort_unstable_by_key(|s| s.readings[0]);
    view.failed.sort_unstable();
    Ok(view)
}
