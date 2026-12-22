//! Native locator actions with pre-dispatch state checks and no input replay.
use super::navigation::NavigationMark;
use super::*;
use crate::browser::page::{Action, Condition, Locator};
use crate::browser::reading::{self, CACHED_SELECTOR};

impl Worker {
    pub(super) async fn page_action(
        &mut self,
        id: Uuid,
        request: Request,
        deadline: Instant,
    ) -> Result<Value, Error> {
        let Request::PageAction {
            page,
            frame,
            locator,
            action,
            force,
            postcondition,
        } = request
        else {
            unreachable!()
        };
        let scope = self
            .action_scope(id, page, frame, deadline)
            .await
            .map_err(reading::before_input)?;
        if self.inputs.held.values().any(|held| !held.empty()) {
            return Err("INPUT_HELD".into());
        }
        let group = format!("testrun-action-{id}");
        let mut ancestors = Vec::new();
        let guards = self
            .ancestor_guards(
                id,
                page,
                &scope,
                &action,
                force,
                &group,
                &mut ancestors,
                deadline,
            )
            .await;
        if let Err(error) = guards {
            for scope in &ancestors {
                let _ = self.release_action_group(scope, &group).await;
            }
            return Err(reading::before_input(error));
        }
        let result = self
            .locator_action(id, page, &scope, &locator, &action, force, &group, deadline)
            .await;
        let cleanup = self.release_action_group(&scope, &group).await;
        let mut ancestor_cleanup = Ok(());
        for scope in &ancestors {
            if let Err(error) = self.release_action_group(scope, &group).await {
                ancestor_cleanup = Err(error);
            }
        }
        result?;
        cleanup.and(ancestor_cleanup).map_err(|mut error| {
            error.partial.get_or_insert_with(
                || json!({"page":page,"dispatchCompleted":true,"replayed":false}),
            );
            error
        })?;
        let observed = if let Some(condition) = postcondition {
            // A URL condition describes the page, not the acted-on element,
            // which a navigation it triggered may have replaced.
            let locator = (!matches!(
                condition,
                Condition::Url { .. } | Condition::UrlMatch { .. }
            ))
            .then_some(locator);
            match self
                .page_wait(
                    id,
                    Request::PageWait {
                        page,
                        frame,
                        locator,
                        condition,
                    },
                    deadline,
                )
                .await
            {
                Ok(value) => Some(value),
                Err(mut error) => {
                    // Keep the wait's own evidence, such as the dialog to answer.
                    let partial = error.partial.get_or_insert_with(|| json!({}));
                    if let Some(partial) = partial.as_object_mut() {
                        partial.insert("dispatchCompleted".into(), json!(true));
                        partial.insert("postconditionSatisfied".into(), json!(false));
                        partial.insert("replayed".into(), json!(false));
                    }
                    return Err(error);
                }
            }
        } else {
            None
        };
        let current = if frame.is_some() {
            self.index.page_frame_after_action(page, scope.frame).ok()
        } else {
            self.index.page_frame(page, None).ok()
        };
        Ok(
            json!({"page":page,"frame":current,"documentReplaced":current.map(|current|current!=scope.frame),"source":"chrome-cdp-action","mode":if matches!(action,Action::Dispatch{..}){"scripted"}else if force{"forced"}else{"normal"},"dispatchCompleted":true,"postcondition":observed}),
        )
    }

    /// Waits until the locator's one element can receive the action, and
    /// returns it, or none when a checkbox already has the wanted state.
    #[expect(
        clippy::too_many_arguments,
        reason = "One owned action transaction carries its exact scope and cleanup group"
    )]
    async fn action_target(
        &mut self,
        id: Uuid,
        scope: &page::Scope,
        locator: &Locator,
        action: &Action,
        force: bool,
        group: &str,
        deadline: Instant,
    ) -> Result<Option<String>, Error> {
        let selector = locator.scoped_selector(scope.frame)?;
        let query = reading::query_with_selector(CACHED_SELECTOR);
        let options = json!({"selector":selector,"read":"frame"});
        let editing = matches!(action, Action::Fill { .. } | Action::Clear {});
        let expression = if editing {
            let prepare = json!({"stage":"prepare","action":action,"force":force});
            let run = include_str!("actions.js");
            format!(
                "(async()=>{{const element=await ({query})({options});const prepared=await ({run})({CACHED_SELECTOR},element,{prepare});return prepared.retry?null:(prepared.error??element);}})()"
            )
        } else {
            format!("({query})({options})")
        };
        loop {
            self.observation_ready(id, deadline)?;
            let value=self.call_read(id,Some(&scope.session),"Runtime.evaluate",json!({"expression":expression,"uniqueContextId":scope.unique,"objectGroup":group,"returnByValue":false,"awaitPromise":true}),deadline).await?;
            if value.get("exceptionDetails").is_some() {
                let error = page::execution_error(&value);
                if error.code == "ELEMENT_NOT_FOUND" && !matches!(locator, Locator::Element { .. })
                {
                    self.observation_tick(deadline).await?;
                    continue;
                }
                return Err(error);
            }
            if editing {
                let result = &value["result"];
                if result["subtype"] == "null" {
                    self.observation_tick(deadline).await?;
                    continue;
                }
                if let Some(error) = result["value"].as_str() {
                    return page::query_result(json!({"error":error})).map(|_| None);
                }
            }
            let object = value["result"]["objectId"]
                .as_str()
                .ok_or("ELEMENT_NOT_FOUND")?
                .to_owned();
            if editing {
                return Ok(Some(object));
            }
            let pointer = matches!(
                action,
                Action::Click {}
                    | Action::DoubleClick {}
                    | Action::Hover {}
                    | Action::Check { .. }
                    | Action::Drag { .. }
            );
            if pointer {
                let scrolled = self
                    .call_read(
                        id,
                        Some(&scope.session),
                        "DOM.scrollIntoViewIfNeeded",
                        json!({"objectId":object}),
                        deadline,
                    )
                    .await;
                if let Err(error) = scrolled {
                    if error.code == "BROWSER_METHOD_FAILED" {
                        self.observation_tick(deadline).await?;
                        continue;
                    }
                    return Err(error);
                }
            }
            let prepared = self
                .action_eval(
                    id,
                    scope,
                    &object,
                    json!({"stage":"prepare","action":action,"force":force}),
                    deadline,
                    false,
                )
                .await?;
            if prepared["done"] == true {
                return Ok(None);
            }
            if prepared["retry"] == true {
                self.call_read(
                    id,
                    Some(&scope.session),
                    "Runtime.releaseObject",
                    json!({"objectId":object}),
                    deadline,
                )
                .await?;
                self.observation_tick(deadline).await?;
                continue;
            }
            return Ok(Some(object));
        }
    }

    #[expect(
        clippy::too_many_arguments,
        reason = "One owned action transaction carries its exact scope and cleanup group"
    )]
    #[expect(
        clippy::too_many_lines,
        reason = "The locator-action interpreter retains balanced native input across its typed action variants"
    )]
    async fn locator_action(
        &mut self,
        id: Uuid,
        page: Reference,
        scope: &page::Scope,
        locator: &Locator,
        action: &Action,
        force: bool,
        group: &str,
        deadline: Instant,
    ) -> Result<(), Error> {
        let native_frame = self
            .index
            .native(scope.frame, Kind::Frame)
            .map_err(resource_error)?;
        let editing = matches!(action, Action::Fill { .. } | Action::Clear {});
        let target = self
            .action_target(id, scope, locator, action, force, group, deadline)
            .await;
        let object = match target {
            Ok(Some(object)) => object,
            Ok(None) => return Ok(()),
            Err(error) => {
                let error = reading::before_input(error);
                let checked = (!force).then_some(action);
                return Err(self.explained(scope, locator, checked, error).await);
            }
        };
        // Navigation the page requests from here on follows from this input.
        self.drain()?;
        let before = self.navigation.mark(&scope.session, &native_frame);
        match action {
            Action::Click {} | Action::DoubleClick {} | Action::Hover {} | Action::Check { .. } => {
                let point = self
                    .action_point(id, page, scope, &object, deadline)
                    .await
                    .map_err(reading::before_input)?;
                self.pointer_action(id, page, point, action, deadline)
                    .await?;
            }
            Action::Drag { target } => {
                let from = self
                    .action_point(id, page, scope, &object, deadline)
                    .await
                    .map_err(reading::before_input)?;
                let to = self
                    .drag_target(id, page, scope, target, group, deadline)
                    .await;
                let to = match to {
                    Ok(to) => to,
                    Err(error) => {
                        let error = reading::before_input(error);
                        return Err(self.explained(scope, target, None, error).await);
                    }
                };
                self.drag_action(id, page, from, to, deadline).await?;
            }
            _ => {
                let result = self
                    .action_eval(
                        id,
                        scope,
                        &object,
                        json!({"stage":"commit","action":action}),
                        deadline,
                        true,
                    )
                    .await?;
                match action {
                    Action::Fill { value } if result["needsInput"] == true => {
                        self.insert_text(id, page, value, deadline).await?
                    }
                    Action::Clear {} if result["needsInput"] == true => {
                        self.press_key(id, page, "Delete", deadline).await?
                    }
                    Action::Type { text } => self.type_text(id, page, text, deadline).await?,
                    Action::Press { key } => self.press_key(id, page, key, deadline).await?,
                    _ => {}
                }
                // Editing has no pointer hit to verify. The caller still
                // releases the action group and observes any postcondition.
                if editing {
                    return Ok(());
                }
            }
        }
        // The input made the page navigate: the element left with its
        // document, so there is nothing to verify.
        if self
            .follow_requested_navigation(id, scope, &native_frame, before, deadline)
            .await?
            || self.index.route(scope.world, Some(Kind::World)).is_err()
        {
            return Ok(());
        }
        let verified = self
            .action_eval(
                id,
                scope,
                &object,
                json!({"stage":"verify","action":action}),
                deadline,
                false,
            )
            .await;
        let Err(mut error) = verified else {
            return Ok(());
        };
        // The action can replace its document while the check is on its way,
        // which leaves nothing to verify.
        if matches!(error.code, "BROWSER_METHOD_FAILED" | "STALE_REFERENCE") {
            self.drain()?;
            if self.index.route(scope.world, Some(Kind::World)).is_err() {
                return Ok(());
            }
        }
        error.partial = Some(json!({"dispatchCompleted":true,"replayed":false}));
        Err(error)
    }

    pub(super) async fn action_eval(
        &mut self,
        id: Uuid,
        scope: &page::Scope,
        object: &str,
        options: Value,
        deadline: Instant,
        mutating: bool,
    ) -> Result<Value, Error> {
        self.index
            .route(scope.world, Some(Kind::World))
            .map_err(resource_error)?;
        // Ancestor checks resolve a frame owner directly and may enter a world
        // that was never initialized by the locator action path.
        let selector = if self
            .action_scope
            .as_ref()
            .is_some_and(|owned| owned.world == scope.world)
        {
            std::borrow::Cow::Borrowed(CACHED_SELECTOR)
        } else {
            std::borrow::Cow::Owned(reading::selector("chromium"))
        };
        let function = format!(
            "function(options){{return ({}) ({},this,options);}}",
            include_str!("actions.js"),
            selector
        );
        let params = json!({"objectId":object,"functionDeclaration":function,"arguments":[{"value":options}],"returnByValue":true,"awaitPromise":true});
        let result = if mutating {
            self.call(
                id,
                Some(&scope.session),
                "Runtime.callFunctionOn",
                params,
                deadline,
            )
            .await?
        } else {
            self.call_read(
                id,
                Some(&scope.session),
                "Runtime.callFunctionOn",
                params,
                deadline,
            )
            .await?
        };
        self.index
            .route(scope.world, Some(Kind::World))
            .map_err(resource_error)?;
        if result.get("exceptionDetails").is_some() {
            return Err(page::execution_error(&result));
        }
        page::query_result(result["result"]["value"].clone())
    }

    /// When the page requested a navigation of the action's frame after
    /// `before`, waits until the new document commits, the load stops, the
    /// frame moves within its document, or the page waits on a JavaScript
    /// dialog, and returns true. Returns false when the page requested none.
    pub(super) async fn follow_requested_navigation(
        &mut self,
        id: Uuid,
        scope: &page::Scope,
        native_frame: &str,
        before: NavigationMark,
        deadline: Instant,
    ) -> Result<bool, Error> {
        self.drain()?;
        if !self
            .navigation
            .mark(&scope.session, native_frame)
            .requested_since(before)
        {
            return Ok(false);
        }
        // Chrome clears the document's contexts before it reports the commit,
        // so the frame's own generation, not its world, marks the new document.
        // Cancellation, lost control and the deadline end the wait; the input
        // was delivered either way.
        while self.observation_ready(id, deadline).is_ok()
            && self.index.route(scope.frame, Some(Kind::Frame)).is_ok()
            && !self
                .navigation
                .mark(&scope.session, native_frame)
                .settled_since(before)
            && !self.dialog_on(&scope.session).is_some()
        {
            self.observation_tick(deadline).await?;
            self.drain()?;
        }
        Ok(true)
    }

    async fn release_action_group(
        &mut self,
        scope: &page::Scope,
        group: &str,
    ) -> Result<(), Error> {
        // A pending dialog blocks script in the document until it is answered.
        // The group then stays until the document goes; the next action's
        // prepare stage replaces its input interceptor.
        if self.index.route(scope.world, Some(Kind::World)).is_err()
            || self.dialog_on(&scope.session).is_some()
        {
            return Ok(());
        }
        if let Some(connection) = &self.connection {
            let deadline = Instant::now() + Duration::from_secs(2);
            let stopped=connection.call(Some(&scope.session),"Runtime.evaluate",json!({"expression":format!("(()=>{{const injected={};const hit=injected.testrunInterceptor?.stop();injected.testrunInterceptor=null;return !hit||hit==='done';}})()",crate::browser::reading::selector("chromium")),"uniqueContextId":scope.unique,"returnByValue":true}),Lane::Ordinary,deadline).await;
            let released = connection
                .call(
                    Some(&scope.session),
                    "Runtime.releaseObjectGroup",
                    json!({"objectGroup":group}),
                    Lane::Control,
                    deadline,
                )
                .await;
            if stopped.is_err() || released.is_err() {
                self.drain()?;
                if self.index.route(scope.world, Some(Kind::World)).is_err() {
                    return Ok(());
                }
            }
            released.map_err(|_| Error::from("ACTION_CLEANUP_PENDING"))?;
            let stopped = stopped.map_err(|_| Error::from("ACTION_CLEANUP_PENDING"))?;
            if stopped["result"]["value"] == false {
                let mut error = Error::from("HIT_TARGET_CHANGED");
                error.partial = Some(json!({"dispatchCompleted":true,"replayed":false}));
                return Err(error);
            }
        }
        Ok(())
    }
}
