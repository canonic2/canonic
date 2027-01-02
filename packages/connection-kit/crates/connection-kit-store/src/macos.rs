//! Exact generic-password operations in a single file keychain.
#![expect(
    unsafe_code,
    reason = "metadata-only Keychain lookup, status and deletion have no safe binding"
)]

use super::{Chunked, CredentialStore, Entries, Secret, StoreError, System, map_error};
use core_foundation::base::TCFType;
use security_framework::{
    base::Error,
    os::macos::{
        keychain::{SecKeychain, SecPreferencesDomain},
        keychain_item::SecKeychainItem,
    },
};
use security_framework_sys::{
    base::{
        SecKeychainRef, errSecDuplicateItem as DUPLICATE, errSecItemNotFound as NOT_FOUND,
        errSecSuccess as SUCCESS,
    },
    keychain::SecKeychainFindGenericPassword,
    keychain_item::SecKeychainItemDelete,
};
use std::ptr;
use zeroize::Zeroizing;

const KEYCHAIN_UNLOCKED: u32 = 1; // kSecUnlockStateStatus in SecKeychain.h

unsafe extern "C" {
    fn SecKeychainGetStatus(keychain: SecKeychainRef, status: *mut u32) -> i32;
}

pub(super) struct Keychain(pub(super) SecKeychain, pub(super) &'static str);

/// A native failure with its operation, numeric status and, for one item, which
/// kind of entry it was. The item's name and contents stay out of the message.
fn error(operation: &str, name: Option<&str>, cause: Error) -> StoreError {
    let entry = match name {
        None => "",
        Some(name) if is_part(name) => " for a session fragment",
        Some(_) => " for the stored entry",
    };
    let detail = |text: String| {
        format!(
            "{operation} failed{entry} with OSStatus {}: {text}",
            cause.code()
        )
    };
    match map_error(keyring::macos::decode_error(cause)) {
        StoreError::Unavailable(text) => StoreError::Unavailable(detail(text)),
        StoreError::Failed(text) => StoreError::Failed(detail(text)),
        StoreError::Locked => StoreError::Locked,
    }
}

/// Whether `name` is a numbered part that [`super::part_name`] built.
fn is_part(name: &str) -> bool {
    name.rsplit_once('.').is_some_and(|(_, index)| {
        !index.is_empty() && index.bytes().all(|byte| byte.is_ascii_digit())
    })
}

impl Keychain {
    fn default_user(service: &'static str) -> Result<Self, StoreError> {
        SecKeychain::default_for_domain(SecPreferencesDomain::User)
            .map(|chain| Self(chain, service))
            .map_err(|cause| error("default keychain lookup", None, cause))
    }

    fn item(&self, name: &str) -> Result<Option<SecKeychainItem>, StoreError> {
        let mut item = ptr::null_mut();
        // SAFETY: Security borrows the keychain and the length-delimited names
        // for this call. Null password outputs request only the item reference.
        let status = unsafe {
            SecKeychainFindGenericPassword(
                self.0.as_CFTypeRef(),
                u32::try_from(self.1.len())
                    .map_err(|_| StoreError::Failed("invalid service length".into()))?,
                self.1.as_ptr().cast(),
                u32::try_from(name.len())
                    .map_err(|_| StoreError::Failed("invalid account length".into()))?,
                name.as_ptr().cast(),
                ptr::null_mut(),
                ptr::null_mut(),
                &raw mut item,
            )
        };
        match status {
            NOT_FOUND => Ok(None),
            // SAFETY: On success Security gives the caller an owned reference.
            SUCCESS if !item.is_null() => Ok(Some(unsafe {
                SecKeychainItem::wrap_under_create_rule(item)
            })),
            SUCCESS => Err(StoreError::Failed("missing keychain item reference".into())),
            code => Err(error("item lookup", Some(name), Error::from_code(code))),
        }
    }
}

impl Entries for Keychain {
    fn get(&self, name: &str) -> Result<Option<Zeroizing<String>>, StoreError> {
        match self.0.find_generic_password(self.1, name) {
            Ok((password, _)) => std::str::from_utf8(password.as_ref())
                .map(|text| Some(Zeroizing::new(text.to_owned())))
                .map_err(|_| StoreError::Failed("invalid credential encoding".into())),
            Err(cause) if cause.code() == NOT_FOUND => Ok(None),
            Err(cause) => Err(error("secret read", Some(name), cause)),
        }
    }

    fn contains(&self, name: &str) -> Result<bool, StoreError> {
        self.item(name).map(|item| item.is_some())
    }

    fn set(&self, name: &str, value: &str) -> Result<(), StoreError> {
        match self.0.add_generic_password(self.1, name, value.as_bytes()) {
            Ok(()) => Ok(()),
            Err(cause) if cause.code() == DUPLICATE => {
                let mut item = self
                    .item(name)?
                    .ok_or_else(|| error("item add", Some(name), cause))?;
                // Update the item in place so native access controls are retained.
                item.set_password(value.as_bytes())
                    .map_err(|cause| error("item update", Some(name), cause))
            }
            Err(cause) => Err(error("item add", Some(name), cause)),
        }
    }

    fn remove(&self, name: &str) -> Result<(), StoreError> {
        let Some(item) = self.item(name)? else {
            return Ok(());
        };
        // macOS may allow metadata deletion while locked. Preserve deferred
        // session cleanup until unlock without requesting the old password.
        let mut state = 0;
        // SAFETY: The live keychain and writable status output are borrowed.
        let status = unsafe { SecKeychainGetStatus(self.0.as_concrete_TypeRef(), &raw mut state) };
        if status != SUCCESS {
            return Err(error(
                "keychain status check",
                None,
                Error::from_code(status),
            ));
        }
        if state & KEYCHAIN_UNLOCKED == 0 {
            return Err(StoreError::Locked);
        }
        // SAFETY: The live item reference is borrowed for this call.
        match unsafe { SecKeychainItemDelete(item.as_concrete_TypeRef()) } {
            SUCCESS | NOT_FOUND => Ok(()),
            code => Err(error("item delete", Some(name), Error::from_code(code))),
        }
    }
}

impl Entries for System {
    fn get(&self, name: &str) -> Result<Option<Zeroizing<String>>, StoreError> {
        Keychain::default_user(self.0)?.get(name)
    }

    fn contains(&self, name: &str) -> Result<bool, StoreError> {
        Keychain::default_user(self.0)?.contains(name)
    }

    fn set(&self, name: &str, value: &str) -> Result<(), StoreError> {
        Keychain::default_user(self.0)?.set(name, value)
    }

    fn remove(&self, name: &str) -> Result<(), StoreError> {
        Keychain::default_user(self.0)?.remove(name)
    }
}

impl CredentialStore for System {
    fn read(&self, id: &str) -> Result<Option<Secret>, StoreError> {
        Chunked(Keychain::default_user(self.0)?).read(id)
    }

    fn write(&self, id: &str, secret: &Secret) -> Result<(), StoreError> {
        Chunked(Keychain::default_user(self.0)?).write(id, secret)
    }

    fn delete(&self, id: &str) -> Result<(), StoreError> {
        Chunked(Keychain::default_user(self.0)?).delete(id)
    }
}

#[cfg(test)]
mod tests {
    use super::{Error, StoreError, error};
    use crate::part_name;

    #[test]
    fn native_failures_name_the_operation_status_and_entry_kind_without_the_item() {
        const INTERNAL: i32 = -67_671; // errSecInternalError
        const NO_KEYCHAIN: i32 = -25_294; // errSecNoSuchKeychain
        let id = "acme-session";
        let failed = |operation: &str, name: Option<&str>| {
            let cause = error(operation, name, Error::from_code(INTERNAL));
            assert!(matches!(cause, StoreError::Failed(_)), "{cause}");
            let text = cause.to_string();
            assert!(text.contains("OSStatus -67671"), "{text}");
            assert!(!text.contains(id), "{text}");
            text
        };
        let entry = failed("secret read", Some(part_name(id, 0).as_str()));
        assert!(
            entry.contains("secret read failed for the stored entry"),
            "{entry}"
        );
        let part = failed("item update", Some(part_name(id, 12).as_str()));
        assert!(
            part.contains("item update failed for a session fragment"),
            "{part}"
        );
        let chain = error(
            "default keychain lookup",
            None,
            Error::from_code(NO_KEYCHAIN),
        );
        assert!(matches!(chain, StoreError::Unavailable(_)), "{chain}");
        assert!(
            chain
                .to_string()
                .contains("default keychain lookup failed with OSStatus -25294"),
            "{chain}"
        );
    }
}
