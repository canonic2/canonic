use super::{
    Claim, Error, Host, Options, Resource, Review, Session, Value, Workspace, required, session,
    session_check,
};
use crate::opencode::api::session::browse::Search;
use std::collections::BTreeSet;

impl Workspace<'_> {
    pub(super) fn interrupt_tree(
        &self,
        actor: &Session<'_>,
        id: &str,
        mut seen: BTreeSet<String>,
        options: &Options<'_>,
        host: &mut impl Host,
    ) -> Result<Value, Error> {
        required(options.max_pages > 0 && seen.insert(id.into()))?;
        let root = self.selected(id, host)?;
        required(host.allow(Review::Interrupt {
            check: session_check("opencode_session_interrupt", Resource::Literal(id)),
            actor: actor.info(),
            target: root.info(),
        }))?;
        session::unchanged(actor, &self.current(host)?)?;
        let mut stack = vec![(root.id, root.info)];
        let mut count = 1;
        while let Some((target, snapshot)) = stack.pop() {
            let fresh = self.api.open_session(&target, |r| host.send(r))?;
            if ["projectID", "location", "parentID"]
                .iter()
                .any(|key| snapshot[*key] != fresh.info()[*key])
            {
                return Err(Error::Response);
            }
            let filter = Search {
                parent: Some(&target),
                ..Search::default()
            };
            let mut children = self.api.sessions(filter, options.max_pages)?;
            fresh.interrupt(false, |request| {
                required(host.claim(Claim::Interrupt(fresh.info())))?;
                host.cancel_jobs(&target)?;
                let result = host.send(request);
                host.cancel_jobs(&target)?;
                result
            })?;
            // A last running step might have created another child. Enumerate
            // only after the interrupt, before proceeding to its descendants.
            while let Some(rows) = children.next(|r| host.send(r))? {
                for child in rows {
                    required(count < options.max_sessions && seen.insert(child.id().into()))?;
                    self.select(child.id(), host)?;
                    count += 1;
                    stack.push((child.id, child.info));
                }
            }
        }
        Ok(format!("Interrupted session {id}.").into())
    }
}
