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

fn error(cause: Error) -> StoreError {
    map_error(keyring::macos::decode_error(cause))
}

impl Keychain {
    fn default_user(service: &'static str) -> Result<Chunked<Self>, StoreError> {
        SecKeychain::default_for_domain(SecPreferencesDomain::User)
            .map(|chain| Chunked(Self(chain, service)))
            .map_err(error)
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
            code => Err(error(Error::from_code(code))),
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
            Err(cause) => Err(error(cause)),
        }
    }

    fn contains(&self, name: &str) -> Result<bool, StoreError> {
        self.item(name).map(|item| item.is_some())
    }

    fn set(&self, name: &str, value: &str) -> Result<(), StoreError> {
        match self.0.add_generic_password(self.1, name, value.as_bytes()) {
            Ok(()) => Ok(()),
            Err(cause) if cause.code() == DUPLICATE => {
                let mut item = self.item(name)?.ok_or_else(|| error(cause))?;
                // Update the item in place so native access controls are retained.
                item.set_password(value.as_bytes()).map_err(error)
            }
            Err(cause) => Err(error(cause)),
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
            return Err(error(Error::from_code(status)));
        }
        if state & KEYCHAIN_UNLOCKED == 0 {
            return Err(StoreError::Locked);
        }
        // SAFETY: The live item reference is borrowed for this call.
        match unsafe { SecKeychainItemDelete(item.as_concrete_TypeRef()) } {
            SUCCESS | NOT_FOUND => Ok(()),
            code => Err(error(Error::from_code(code))),
        }
    }
}

impl CredentialStore for System {
    fn read(&self, id: &str) -> Result<Option<Secret>, StoreError> {
        Keychain::default_user(self.0)?.read(id)
    }

    fn write(&self, id: &str, secret: &Secret) -> Result<(), StoreError> {
        Keychain::default_user(self.0)?.write(id, secret)
    }

    fn delete(&self, id: &str) -> Result<(), StoreError> {
        Keychain::default_user(self.0)?.delete(id)
    }
}
