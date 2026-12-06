//! Hub bridge entries and native-client login helpers shared by credential
//! setup, app provisioning and agent configuration publication.

pub(crate) mod bridge;
pub(crate) mod native;

pub(crate) use crate::integrations::native_client::Client;
