//! Registry-indexed integration selection shared by interfaces.
use crate::review::integrations::host_definition::{self, Host};

/// The Hub integration bit, above the adapter indexes.
const HUB_BIT: u64 = 1 << 62;
/// Retired ownership can be selected only for removal.
const RETIRED_BIT: u64 = 1 << 63;
/// Adapter indexes stay below the host bits.
const ADAPTER_LIMIT: usize = 62;

/// Plan-engine selection; no selection authorizes tool execution.
#[derive(Clone, Copy)]
pub(crate) enum IntegrationChoice {
    /// Preserve existing registration, resuming any confirmed repair plan.
    Keep,
    /// Install the agents in this set, indexed by the immutable adapter
    /// registry, with Hub above the native adapters.
    Agents(u64),
    /// Remove selected adapters while preserving the others; zero opens selection.
    RemoveAgents(u64),
}

#[cfg(test)]
impl IntegrationChoice {
    /// Install one registered agent.
    pub(crate) fn agent(id: &str) -> Self {
        Self::Agents(Self::bits(&[id]).expect("registered agent"))
    }
    /// Install the mutually compatible baseline used by shared fixtures.
    /// Copilot remains explicit because it imports incompatible Claude hooks.
    pub(crate) fn all() -> Self {
        let ids: Vec<_> = crate::agents::ADAPTERS
            .iter()
            .map(|a| a.spec().id)
            .filter(|id| *id != "copilot-cli")
            .collect();
        Self::Agents(Self::bits(&ids).expect("registered compatible agents"))
    }
    /// Remove every Shield-owned agent registration.
    pub(crate) fn remove_all() -> Self {
        Self::RemoveAgents(Self::every())
    }
    fn every() -> u64 {
        let ids: Vec<_> = crate::agents::ADAPTERS
            .iter()
            .map(|a| a.spec().id)
            .collect();
        Self::bits(&ids).expect("registered agents")
    }
}

impl IntegrationChoice {
    pub(crate) fn contains(self, agent: &str) -> bool {
        if agent == host_definition::BOX.id {
            return matches!(self, Self::RemoveAgents(bits) if bits & RETIRED_BIT != 0);
        }
        match self {
            Self::Agents(bits) | Self::RemoveAgents(bits) => {
                if agent == host_definition::HUB.id {
                    return bits & HUB_BIT != 0;
                }
                crate::agents::ADAPTERS
                    .iter()
                    .position(|a| a.spec().id == agent)
                    .is_some_and(|i| i < ADAPTER_LIMIT && bits & (1 << i) != 0)
            }
            Self::Keep => false,
        }
    }

    /// The selected agent manager.
    pub(crate) fn host(self) -> Option<&'static Host> {
        host_definition::RECEIPT_HOSTS
            .into_iter()
            .find(|host| self.contains(host.id))
    }

    /// Keep publisher setup separate from direct native setup.
    pub(crate) fn check_routes(self) -> Result<(), crate::review::Error> {
        use crate::review::Error;
        let Self::Agents(bits) = self else {
            return Ok(());
        };
        if bits & HUB_BIT != 0 && bits & !HUB_BIT != 0 {
            return Err(Error::Invalid(
                "choose only --agent hub, or native agents without Hub; both routes would publish competing Shield entries",
            ));
        }
        Ok(())
    }

    /// The registry-indexed set of `agents`.
    pub(crate) fn bits(agents: &[impl AsRef<str>]) -> Result<u64, crate::review::Error> {
        Self::target_bits(agents, false)
    }

    pub(crate) fn removal_bits(agents: &[impl AsRef<str>]) -> Result<u64, crate::review::Error> {
        Self::target_bits(agents, true)
    }

    fn target_bits(agents: &[impl AsRef<str>], remove: bool) -> Result<u64, crate::review::Error> {
        use crate::review::Error;
        let mut bits = 0u64;
        for id in agents {
            if id.as_ref() == host_definition::BOX.id {
                if !remove {
                    return Err(Error::Invalid(host_definition::RETIRED_SETUP));
                }
                bits |= RETIRED_BIT;
                continue;
            }
            if id.as_ref() == host_definition::HUB.id {
                bits |= HUB_BIT;
                continue;
            }
            let index = crate::agents::ADAPTERS
                .iter()
                .position(|a| a.spec().id == id.as_ref())
                .filter(|index| *index < ADAPTER_LIMIT)
                .ok_or(Error::Invalid(
                    "unknown Shield integration; select a registered agent or Hub",
                ))?;
            bits |= 1u64
                .checked_shl(
                    u32::try_from(index).map_err(|_| Error::Invalid("too many agent adapters"))?,
                )
                .ok_or(Error::Invalid("too many agent adapters"))?;
        }
        Ok(bits)
    }
}
