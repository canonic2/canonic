//! Composition of browser workflows with the manager's pool. Each browser
//! connection is a `browser:<connectionId>` target in the pool, beside the
//! devices and other browsers, usable by every client.
use super::*;

impl Caller {
    pub(super) async fn browser_call(&mut self, name: &str, args: Value) -> Result<Value> {
        let mut value = self
            .browser_call_raw(name, args)
            .await
            .map_err(super::browser_output::refusal)?;
        super::browser_output::present(name, &mut value);
        Ok(value)
    }

    async fn browser_call_raw(&mut self, name: &str, mut args: Value) -> Result<Value> {
        crate::browser::surface::validate(name, &args)?;
        if matches!(name, "browser_list" | "browser_doctor") {
            return crate::browser::inspect(name, args);
        }
        let target = args
            .as_object_mut()
            .and_then(|args| args.remove("targetId"))
            .as_ref()
            .and_then(Value::as_str)
            .map(crate::browser::runtime::connection)
            .transpose()?;
        let (Some(service), Some(id)) = (self.service.as_ref(), self.pool.as_deref()) else {
            if let Some(target) = target {
                args["targetId"] = json!(crate::browser::runtime::target(target));
            }
            return crate::browser::runtime::offline(
                self.pool_records()?,
                self.service.is_some(),
                &args,
            )
            .await;
        };
        let (generation, directory) = service.browser_identity()?;
        if name == "browser_connect" {
            let options: crate::browser::contract::ConnectOptions =
                serde_json::from_value(args.clone()).map_err(|e| Error::invalid(e.to_string()))?;
            options
                .validate()
                .map_err(crate::browser::runtime::launch_options_error)?;
            // Each connect starts another browser, a target of its own.
            let connection = uuid::Uuid::new_v4();
            let target = crate::browser::runtime::target(connection);
            service.claim(&target)?;
            #[cfg(target_os = "macos")]
            if let Some(resources) = &service.retained_resources {
                let result = resources.start_browser(
                    connection,
                    json!({"pool":id,"generation":generation,"options":args}),
                );
                if result
                    .as_ref()
                    .is_err_and(|error| error.code != "OUTCOME_UNKNOWN")
                {
                    resources.forget(&target);
                    service.release_target(&target);
                }
                return service.with_browser_record(id, &directory, result);
            }
            let result = service
                .browsers
                .connect(id, generation, &directory, connection, options)
                .await;
            if result.is_err() {
                service.release_target(&target);
            }
            return service.with_browser_record(id, &directory, result);
        }
        let result = service.browser_request(id, name, args, target).await;
        if name == "browser_status" {
            return result;
        }
        service.with_browser_record(id, &directory, result)
    }
}

impl service::Service {
    pub(super) async fn browser_request(
        &self,
        id: &str,
        name: &str,
        args: Value,
        target: Option<uuid::Uuid>,
    ) -> Result<Value> {
        #[cfg(target_os = "macos")]
        if let Some(resources) = &self.retained_resources {
            use crate::browser::runtime;
            if runtime::retained_status_list(name, &args, target)? {
                return runtime::retained_status_page(
                    id,
                    &args,
                    &self.browser_targets(),
                    |target| retained_browser_snapshot(resources, target, &args),
                );
            }
            let targets = self.browser_targets();
            let explicit = target.or_else(|| {
                runtime::referenced(&args["request"])
                    .filter(|id| targets.contains(&runtime::target(*id)))
            });
            let mut route = explicit
                .map(runtime::target)
                .as_deref()
                .and_then(|target| resources.route(target));
            if explicit.is_none() {
                if let Some(operation) = args["operationId"].as_str() {
                    for target in &targets {
                        if let Some(candidate) = resources.route(target)
                            && candidate
                                .call("browser_has_operation", json!(operation))
                                .await
                                .is_ok_and(|found| found == true)
                        {
                            route = Some(candidate);
                            break;
                        }
                    }
                }
                if route.is_none() {
                    match targets.as_slice() {
                        [target] => route = resources.route(target),
                        [] => {}
                        _ => {
                            return Err(Error::new(
                                "TARGET_REQUIRED",
                                "Several browsers are connected; name one with targetId",
                            )
                            .details(
                                json!({"targets":targets,"admitted":false,"dispatched":false}),
                            ));
                        }
                    }
                }
            }
            let route = route
                .ok_or_else(|| Error::new("NOT_CONNECTED", "That browser is not connected"))?;
            return route.call(name, args).await;
        }
        self.browsers.call(id, name, args, target).await
    }

    pub(super) fn browser_snapshots(
        &self,
        id: &str,
        record: &std::path::Path,
    ) -> Result<Vec<Value>> {
        let mut rows = self.raw_browser_snapshots(id, record)?;
        for row in &mut rows {
            super::browser_output::snapshot(row);
        }
        Ok(rows)
    }

    fn raw_browser_snapshots(&self, id: &str, record: &std::path::Path) -> Result<Vec<Value>> {
        #[cfg(target_os = "macos")]
        if let Some(resources) = &self.retained_resources {
            let args = json!({"includeDetails":true});
            return crate::browser::runtime::retained_status_records(
                &self.browser_targets(),
                record,
                |target| retained_browser_snapshot(resources, target, &args),
            );
        }
        let _ = record;
        Ok(self.browsers.snapshots(id))
    }

    pub(super) async fn close_browser(&self, id: &str, connection: uuid::Uuid) -> Result<Value> {
        #[cfg(target_os = "macos")]
        if let Some(resources) = &self.retained_resources {
            let target = crate::browser::runtime::target(connection);
            let result = match resources.route(&target) {
                Some(route) => route
                    .call("browser_disconnect", Value::Null)
                    .await
                    .map_err(super::browser_output::refusal)?,
                None => json!({"closed":true}),
            };
            if result["closed"] == true {
                resources.forget(&target);
            }
            return Ok(result);
        }
        self.browsers
            .close_connection(id, connection)
            .await
            .map_err(super::browser_output::refusal)
    }

    pub(super) fn browser_evidence(
        &self,
        id: &str,
        target: &str,
        operation: &str,
        request: &Value,
    ) -> Result<Value> {
        #[cfg(target_os = "macos")]
        if let Some(resources) = &self.retained_resources {
            let route = resources
                .route(target)
                .ok_or_else(|| Error::new("NOT_CONNECTED", "That browser is not connected"))
                .map_err(super::browser_output::refusal)?;
            return route
                .call_now(
                    "browser_evidence",
                    json!({"operationId":operation,"request":request}),
                )
                .map_err(super::browser_output::refusal);
        }
        self.browsers
            .diagnostic_operation(id, target, operation, request)
            .map_err(super::browser_output::refusal)
    }
}

#[cfg(target_os = "macos")]
fn retained_browser_snapshot(
    resources: &super::retained::Resources,
    target: &str,
    args: &Value,
) -> Result<Value> {
    let route = resources.route(target).ok_or_else(|| {
        Error::new(
            "OWNER_UNAVAILABLE",
            "The retained browser owner is unavailable",
        )
    })?;
    route.call_now("browser_snapshot", args.clone())
}
