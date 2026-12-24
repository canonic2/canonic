//! Group authorized HTTP quota sources across environments. The host
//! controls which remote endpoints may share a row. This does not merge
//! accounts, authorize HTTP requests or store credentials.
use super::{Error, valid};
use std::{
    collections::{BTreeMap, BTreeSet},
    net::IpAddr,
};
use url::{Host, Url};

pub mod accounts;

/// A configuration address. Change the revision whenever the effective
/// binding changes, including removal and recreation under the same ID.
#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub struct Target<'a> {
    pub environment: &'a str,
    pub id: &'a str,
    pub revision: u64,
}

#[derive(Clone, Copy)]
pub struct Source<'a> {
    pub target: Target<'a>,
    /// A private canonical address without credentials, if known.
    pub endpoint: Option<&'a str>,
    pub enabled: bool,
    /// Most recent account observation in Unix milliseconds, if any.
    pub checked_ms: Option<i64>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum State {
    On,
    Off,
    Mixed,
}

#[derive(Clone, Copy)]
pub enum Change {
    SetEnabled(bool),
    Remove,
}

#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
enum Key<'a> {
    Local(&'a str, &'a str, Option<&'a str>),
    Remote(&'a str),
}

/// One group of settings. Use member identities for presentation, never
/// a display label or a URL as a destination for an edit.
pub struct Row<'a> {
    key: Key<'a>,
    members: BTreeMap<Target<'a>, bool>,
    latest: Option<(i64, Target<'a>)>,
}

impl<'a> Row<'a> {
    pub fn members(&self) -> impl ExactSizeIterator<Item = (Target<'a>, bool)> + '_ {
        self.members
            .iter()
            .map(|(&target, &enabled)| (target, enabled))
    }

    #[must_use]
    pub fn state(&self) -> State {
        let enabled = self.members.values().filter(|&&v| v).count();
        if enabled == 0 {
            State::Off
        } else if enabled == self.members.len() {
            State::On
        } else {
            State::Mixed
        }
    }

    /// Read quota data from the freshest source. Ties keep input order.
    #[must_use]
    pub fn latest(&self) -> Option<Target<'a>> {
        self.latest.map(|(_, target)| target)
    }

    /// Revalidate against a freshly grouped, complete settings snapshot.
    /// Return only the exact targets requiring a change. The caller must
    /// authorize and compare each revision again when applying the edit.
    ///
    /// # Errors
    /// Rejects a missing or ambiguous group or a change of configuration.
    pub fn plan(&self, current: &[Row<'_>], change: Change) -> Result<Vec<Target<'a>>, Error> {
        let mut rows = current.iter().filter(|row| row.key == self.key);
        let row = rows.next().ok_or(Error::Invalid)?;
        if rows.next().is_some() || row.members != self.members {
            return Err(Error::Invalid);
        }
        Ok(self
            .members()
            .filter_map(|(target, enabled)| match change {
                Change::SetEnabled(next) if next == enabled => None,
                _ => Some(target),
            })
            .collect())
    }
}

fn local(address: IpAddr) -> bool {
    let ip = address.to_canonical();
    ip.is_loopback() || ip.is_unspecified()
}

fn machine_local(host: &Host<&str>) -> bool {
    match host {
        Host::Ipv4(v4) => local((*v4).into()),
        Host::Ipv6(v6) => local((*v6).into()),
        Host::Domain(domain) => {
            let name = domain.trim_end_matches('.');
            name.is_empty()
                || name == "localhost"
                || name.ends_with(".localhost")
                || matches!(Host::parse(name),Ok(Host::Ipv4(v4)) if local(v4.into()))
        }
    }
}

impl<'a> Source<'a> {
    fn key(&self, share_remote: &mut impl FnMut(&Url) -> bool) -> Result<Key<'a>, Error> {
        let local = Key::Local(self.target.environment, self.target.id, self.endpoint);
        let Some(endpoint) = self.endpoint else {
            return Ok(local);
        };
        let url = Url::parse(endpoint).map_err(|_| Error::Invalid)?;
        if !valid(endpoint)
            || endpoint.contains(char::is_whitespace)
            || !matches!(url.scheme(), "http" | "https")
            || endpoint.split_once("://").is_none_or(|(scheme, tail)| {
                !scheme.eq_ignore_ascii_case(url.scheme()) || tail.starts_with('/')
            })
            || !url.username().is_empty()
            || url.password().is_some()
            || url.fragment().is_some()
            || endpoint.contains('\\')
        {
            return Err(Error::Invalid);
        }
        let host = url.host().ok_or(Error::Invalid)?;
        Ok(if !machine_local(&host) && share_remote(&url) {
            Key::Remote(endpoint)
        } else {
            local
        })
    }
}

/// Group exact, host-approved remote endpoints. Missing, wildcard and
/// loopback addresses stay scoped to the environment and source ID.
/// Each input must describe one distinct authorized configuration.
///
/// # Errors
/// Rejects bad identifiers, duplicate IDs within an environment,
/// URL credentials, fragments and invalid HTTP endpoints.
pub fn group<'a>(
    sources: impl IntoIterator<Item = Source<'a>>,
    mut share_remote: impl FnMut(&Url) -> bool,
) -> Result<Vec<Row<'a>>, Error> {
    let mut seen = BTreeSet::new();
    let mut rows = BTreeMap::new();
    for source in sources {
        let target = source.target;
        if !valid(target.environment) || !valid(target.id) {
            return Err(Error::Invalid);
        }
        if !seen.insert((target.environment, target.id)) {
            return Err(Error::Duplicate);
        }
        let key = source.key(&mut share_remote)?;
        let row = rows.entry(key).or_insert_with(|| Row {
            key,
            members: BTreeMap::new(),
            latest: None,
        });
        row.members.insert(target, source.enabled);
        if let Some(at) = source.checked_ms
            && row.latest.is_none_or(|(prior, _)| at > prior)
        {
            row.latest = Some((at, target));
        }
    }
    Ok(rows.into_values().collect())
}
