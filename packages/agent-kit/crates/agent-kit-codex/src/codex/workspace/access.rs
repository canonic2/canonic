use super::{Result, Value, invalid};
use serde::Serialize;

/// The native sandbox for a thread. Omitting it inherits the provider setting.
#[derive(Clone, Copy, Serialize)]
#[serde(rename_all = "kebab-case")]
pub enum Sandbox {
    ReadOnly,
    WorkspaceWrite,
    DangerFullAccess,
}

/// Native review request policy. The host chooses every delegated decision.
#[derive(Clone, Copy, Serialize)]
#[serde(rename_all = "kebab-case")]
pub enum Approval {
    Untrusted,
    OnRequest,
    Never,
    Granular {
        sandbox_approval: bool,
        rules: bool,
        skill_approval: bool,
        request_permissions: bool,
        mcp_elicitations: bool,
    },
}

#[derive(Clone, Copy, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Reviewer {
    User,
    AutoReview,
    GuardianSubagent,
}

/// Independent thread overrides, all inherited unless explicitly supplied.
#[derive(Clone, Copy, Default, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Access {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub sandbox: Option<Sandbox>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub approval_policy: Option<Approval>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub approvals_reviewer: Option<Reviewer>,
}

impl Access {
    /// Merge these fields into a native thread/start or thread/resume request.
    #[must_use]
    pub fn thread_params(self) -> Value {
        serde_json::json!(self)
    }
}

/// Private response to a successful requirements probe, including future
/// fields and policies the host may need to interpret separately.
pub struct Requirements(Value);

fn valid_name(value: &Value) -> bool {
    value.as_str().is_some_and(|s| !s.trim().is_empty())
}

fn member(policy: &Value, key: &str, value: &Value) -> bool {
    policy[key]
        .as_array()
        .is_none_or(|items| items.contains(value))
}

impl Requirements {
    pub(in crate::codex) fn parse(data: Value) -> Result<Self> {
        let policy = data.get("requirements").ok_or_else(invalid)?;
        if !(policy.is_object() || policy.is_null())
            || !(policy["modelProvider"].is_null() || valid_name(&policy["modelProvider"]))
            || policy
                .get("allowLocal")
                .is_some_and(|value| !value.is_boolean())
        {
            return Err(invalid());
        }
        for key in [
            "allowedModelProviders",
            "allowedLoginMethods",
            "allowedSandboxModes",
            "allowedApprovalPolicies",
        ] {
            if policy[key].is_null() {
                continue;
            }
            let values = policy[key].as_array().ok_or_else(invalid)?;
            if !values
                .iter()
                .all(|v| valid_name(v) || (key == "allowedApprovalPolicies" && v.is_object()))
            {
                return Err(invalid());
            }
        }
        Ok(Self(data))
    }

    #[must_use]
    pub fn raw(&self) -> &Value {
        &self.0
    }

    /// A reported null means no configured requirements. A failed request
    /// never yields this type.
    #[must_use]
    pub fn policy(&self) -> Option<&Value> {
        self.0.get("requirements").filter(|v| v.is_object())
    }

    /// Only test the named sandbox and approval allowlists. This is a
    /// presentation filter. Reviewer, model, feature and network constraints
    /// remain independent, and the server enforces the effective policy.
    #[must_use]
    pub fn matches_access(&self, access: Access) -> bool {
        let policy = &self.0["requirements"];
        let fields = access.thread_params();
        (access.sandbox.is_none() || member(policy, "allowedSandboxModes", &fields["sandbox"]))
            && (access.approval_policy.is_none()
                || member(policy, "allowedApprovalPolicies", &fields["approvalPolicy"]))
    }

    /// Both an exact managed provider and an allowlist can apply.
    #[must_use]
    pub fn matches_provider(&self, provider: &str) -> bool {
        let policy = &self.0["requirements"];
        !provider.trim().is_empty()
            && policy["modelProvider"]
                .as_str()
                .is_none_or(|id| id == provider)
            && member(policy, "allowedModelProviders", &Value::from(provider))
    }

    #[must_use]
    pub fn matches_login(&self, method: &str) -> bool {
        !method.trim().is_empty()
            && member(
                &self.0["requirements"],
                "allowedLoginMethods",
                &Value::from(method),
            )
    }

    /// Whether the reported requirements permit local sessions. Older
    /// providers omit the flag when no restriction is set.
    #[must_use]
    pub fn allows_local(&self) -> bool {
        self.0["requirements"]["allowLocal"] != false
    }
}
