//! Per-user Windows state protection through safe handle-based security APIs.
use std::{
    fs::{File, OpenOptions},
    io,
    os::windows::fs::{MetadataExt, OpenOptionsExt},
    path::Path,
};
use windows_permissions::{
    LocalBox, SecurityDescriptor, Sid,
    constants::{AccessRights, AceFlags, AceType, SeObjectType, SecurityInformation},
    wrappers,
};
use winsafe::{self as w, co};

fn refused() -> io::Error {
    io::Error::new(
        io::ErrorKind::PermissionDenied,
        "Shield state requires private Windows permissions",
    )
}

fn current_sid() -> io::Result<String> {
    let token = w::HACCESSTOKEN::GetCurrentProcessToken();
    let information = token
        .GetTokenInformation(co::TOKEN_INFORMATION_CLASS::User)
        .map_err(|error| io::Error::other(error.to_string()))?;
    let w::TokenInfo::User(user) = information else {
        return Err(refused());
    };
    Ok(user.User.Sid().ok_or_else(refused)?.to_string())
}

fn open(path: &Path, modify: bool) -> io::Result<File> {
    // READ_CONTROL and FILE_READ_ATTRIBUTES; mutation additionally needs WRITE_DAC.
    let access = 0x0002_0080 | if modify { 0x0004_0000 } else { 0 };
    let file = OpenOptions::new()
        .read(true)
        .access_mode(access)
        .custom_flags(0x0200_0000 | 0x0020_0000)
        .open(path)?;
    if file.metadata()?.file_attributes() & 0x0400 != 0 {
        return Err(refused());
    }
    Ok(file)
}

fn descriptor(file: &File) -> io::Result<LocalBox<SecurityDescriptor>> {
    wrappers::GetSecurityInfo(
        file,
        SeObjectType::SE_FILE_OBJECT,
        SecurityInformation::Owner | SecurityInformation::Dacl,
    )
}

// The Windows Modules Installer service owns protected operating-system images.
const TRUSTED_INSTALLER: &str = "S-1-5-80-956008885-3418522649-1831038044-1853292631-2271478464";

fn trusted_system_sid(sid: &Sid) -> bool {
    ["S-1-5-18", "S-1-5-32-544", TRUSTED_INSTALLER].contains(&sid.to_string().as_str())
}

fn check_system(sd: &SecurityDescriptor) -> io::Result<()> {
    let refuse = || {
        io::Error::new(
            io::ErrorKind::PermissionDenied,
            "Windows system resource is not protected from ordinary-user writes",
        )
    };
    if sd.owner().is_none_or(|sid| !trusted_system_sid(sid)) {
        return Err(refuse());
    }
    let acl = sd.dacl().ok_or_else(refuse)?;
    if acl.len() > 128 {
        return Err(refuse());
    }
    for index in 0..acl.len() {
        let ace = acl.get_ace(index).ok_or_else(refuse)?;
        if ace.flags().contains(AceFlags::InheritOnly)
            || ace.ace_type() == AceType::ACCESS_DENIED_ACE_TYPE
        {
            continue;
        }
        // Generic/all writes, file data/EA/attributes, child deletion, DELETE,
        // WRITE_DAC and WRITE_OWNER can change code or its launch namespace.
        if ace.ace_type() != AceType::ACCESS_ALLOWED_ACE_TYPE
            || (ace.mask().bits() & 0x500d_0156 != 0
                && ace.sid().is_none_or(|sid| !trusted_system_sid(sid)))
        {
            return Err(refuse());
        }
    }
    Ok(())
}

/// Hold protected OS code without write/delete sharing, or an OS directory
/// without delete sharing. Security reads remain separate from per-user state.
pub(crate) fn open_system(path: &Path, directory: bool) -> io::Result<File> {
    let file = OpenOptions::new()
        .read(true)
        .share_mode(if directory { 3 } else { 1 })
        .custom_flags(0x0200_0000 | 0x0020_0000)
        .open(path)?;
    let metadata = file.metadata()?;
    if metadata.file_attributes() & 0x0400 != 0
        || if directory {
            !metadata.is_dir()
        } else {
            !metadata.is_file()
        }
    {
        return Err(io::Error::new(
            io::ErrorKind::PermissionDenied,
            "unsupported Windows system resource",
        ));
    }
    check_system(descriptor(&file)?.as_ref())?;
    unchanged(path, &file)?;
    Ok(file)
}

fn owner_matches(sd: &SecurityDescriptor, user: &Sid) -> bool {
    // SYSTEM and Administrators retain the OS's privileged owner authority.
    sd.owner().is_some_and(|owner| {
        owner == user || ["S-1-5-18", "S-1-5-32-544"].contains(&owner.to_string().as_str())
    })
}

fn check(sd: &SecurityDescriptor, user: &Sid) -> io::Result<()> {
    if !owner_matches(sd, user) {
        return Err(refused());
    }
    let acl = sd.dacl().ok_or_else(refused)?;
    if acl.len() > 128 {
        return Err(refused());
    }
    for index in 0..acl.len() {
        let ace = acl.get_ace(index).ok_or_else(refused)?;
        if ace.ace_type() == AceType::ACCESS_DENIED_ACE_TYPE {
            continue;
        }
        if ace.ace_type() != AceType::ACCESS_ALLOWED_ACE_TYPE
            || ace
                .sid()
                .is_none_or(|sid| sid != user && sid.to_string() != "S-1-5-18")
        {
            return Err(refused());
        }
    }
    let trustee = user.into();
    if !acl
        .effective_rights(&trustee)
        .map_err(|error| io::Error::other(error.to_string()))?
        .contains(AccessRights::FileAllAccess)
    {
        return Err(refused());
    }
    Ok(())
}

fn unchanged(path: &Path, file: &File) -> io::Result<()> {
    let before = winapi_util::file::information(file)?;
    let current = open(path, false)?;
    let after = winapi_util::file::information(&current)?;
    if (before.volume_serial_number(), before.file_index())
        != (after.volume_serial_number(), after.file_index())
    {
        return Err(refused());
    }
    Ok(())
}

/// Hold a regular settings file without following a swapped final reparse point.
///
/// # Errors
///
/// Returns an error if the path fails inspection as a single-link regular file
/// without a final reparse point, or if reopening it fails to confirm its identity.
pub fn read_regular(path: &Path) -> io::Result<File> {
    let file = OpenOptions::new()
        .read(true)
        .custom_flags(0x0020_0000)
        .open(path)?;
    let metadata = file.metadata()?;
    if !metadata.is_file()
        || metadata.file_attributes() & 0x0400 != 0
        || winapi_util::file::information(&file)?.number_of_links() != 1
    {
        return Err(refused());
    }
    unchanged(path, &file)?;
    Ok(file)
}

/// Inspect regular-file identity without requesting data access.
///
/// # Errors
///
/// Returns an error if the path fails inspection as a single-link regular file
/// without a final reparse point, or if reopening it fails to confirm its identity.
pub fn inspect_regular(path: &Path) -> io::Result<File> {
    let file = open(path, false)?;
    if !file.metadata()?.is_file() || winapi_util::file::information(&file)?.number_of_links() != 1
    {
        return Err(refused());
    }
    unchanged(path, &file)?;
    Ok(file)
}

/// Verify a private state file or directory without changing it.
///
/// # Errors
///
/// Returns an error if the path cannot be inspected, refers to a reparse point,
/// fails the ownership or discretionary access checks, or changes identity.
pub fn check_private(path: &Path) -> io::Result<()> {
    let file = open(path, false)?;
    check_private_file(&file)?;
    unchanged(path, &file)
}

/// Check discretionary privacy on a caller-held object without reopening it.
///
/// # Errors
///
/// Returns an error if the process user SID or the security descriptor cannot be
/// read, or if the object's owner or discretionary access fails verification.
pub fn check_private_file(file: &File) -> io::Result<()> {
    let user: LocalBox<Sid> = current_sid()?.parse().map_err(|_| refused())?;
    check(descriptor(file)?.as_ref(), &user)
}

/// Restrict an operator-owned state directory before it receives private data.
///
/// # Errors
///
/// Returns an error if the path cannot be opened for permission changes, is a
/// reparse point, fails the ownership check, or changes identity. Also returns
/// an error if applying or verifying the private access list fails.
pub fn make_private(path: &Path) -> io::Result<()> {
    let mut file = open(path, true)?;
    make_private_file(&mut file)?;
    unchanged(path, &file)
}

/// Verify the owner of a file or directory without requiring it to be private.
///
/// # Errors
///
/// Returns an error if the path cannot be inspected, refers to a reparse point,
/// or belongs to anyone but the process user, SYSTEM or the Administrators group.
pub fn check_owned(path: &Path) -> io::Result<()> {
    let file = open(path, false)?;
    check_owned_file(&file)?;
    unchanged(path, &file)
}

/// Verify ownership of a caller-held object before changing its permissions.
///
/// # Errors
///
/// Returns an error if the process user SID or object owner cannot be read, or
/// if the owner falls outside the accepted set of the process user, SYSTEM,
/// and the Administrators group.
pub fn check_owned_file(file: &File) -> io::Result<()> {
    let user: LocalBox<Sid> = current_sid()?.parse().map_err(|_| refused())?;
    if !owner_matches(descriptor(file)?.as_ref(), &user) {
        return Err(refused());
    }
    Ok(())
}

/// Create a file and restrict its security descriptor through the same handle.
///
/// # Errors
///
/// Returns an error if the file cannot be created or its private access list
/// cannot be set and verified. The new file may remain if restriction fails.
pub fn create_private_file(options: &mut OpenOptions, path: &Path, read: bool) -> io::Result<File> {
    // GENERIC_WRITE, READ_CONTROL, WRITE_DAC and FILE_READ_ATTRIBUTES, plus
    // GENERIC_READ when the caller needs to read or lock the new file.
    let access = 0x4006_0080 | if read { 0x8000_0000 } else { 0 };
    let mut file = options
        .read(read)
        .write(true)
        .create_new(true)
        .access_mode(access)
        .open(path)?;
    make_private_file(&mut file)?;
    Ok(file)
}

/// Restrict the held object without reopening a potentially changed pathname.
///
/// # Errors
///
/// Returns an error if the process user SID or the object's security descriptor
/// cannot be read, ownership verification fails, or the private access list
/// cannot be prepared, applied, or verified.
pub fn make_private_file(file: &mut File) -> io::Result<()> {
    let sid = current_sid()?;
    let user: LocalBox<Sid> = sid.parse().map_err(|_| refused())?;
    if !owner_matches(descriptor(file)?.as_ref(), &user) {
        return Err(refused());
    }
    let desired: LocalBox<SecurityDescriptor> = format!("D:P(A;OICI;FA;;;{sid})(A;OICI;FA;;;SY)")
        .parse()
        .map_err(|_| refused())?;
    wrappers::SetSecurityInfo(
        file,
        SeObjectType::SE_FILE_OBJECT,
        SecurityInformation::Dacl | SecurityInformation::ProtectedDacl,
        None,
        None,
        desired.dacl(),
        None,
    )
    .map_err(|error| io::Error::other(error.to_string()))?;
    check(descriptor(file)?.as_ref(), &user)?;
    Ok(())
}

/// Preserve a settings file's discretionary access and inheritance on replacement.
///
/// # Errors
///
/// Returns an error if the target cannot be inspected as a single-link regular
/// file without a final reparse point, its identity changes, or the replacement's
/// discretionary access list and inheritance cannot be copied and verified.
pub fn copy_dacl(replacement: &mut File, target: &Path) -> io::Result<()> {
    let source = open(target, false)?;
    if !source.metadata()?.is_file()
        || winapi_util::file::information(&source)?.number_of_links() != 1
    {
        return Err(refused());
    }
    let original = wrappers::GetSecurityInfo(
        &source,
        SeObjectType::SE_FILE_OBJECT,
        SecurityInformation::Dacl,
    )?;
    let sddl = original.as_sddl()?;
    let expected = access_list(sddl.to_str().ok_or_else(refused)?).ok_or_else(refused)?;
    let inheritance = if expected.0.contains('P') {
        SecurityInformation::ProtectedDacl
    } else {
        SecurityInformation::UnprotectedDacl
    };
    wrappers::SetSecurityInfo(
        replacement,
        SeObjectType::SE_FILE_OBJECT,
        SecurityInformation::Dacl | inheritance,
        None,
        None,
        original.dacl(),
        None,
    )?;
    let copied = wrappers::GetSecurityInfo(
        replacement,
        SeObjectType::SE_FILE_OBJECT,
        SecurityInformation::Dacl,
    )?;
    let copied = copied.as_sddl()?;
    if access_list(copied.to_str().ok_or_else(refused)?) != Some(expected) {
        return Err(refused());
    }
    unchanged(target, &source)
}

/// The protection flags and entries of a discretionary access list. Windows
/// also reports the owner and group of a list created without `AI`, and adds
/// `AI` when it sets one. `AR` only requests that. None changes who has access.
fn access_list(sddl: &str) -> Option<(String, &str)> {
    let list = &sddl[sddl.find("D:")? + 2..];
    let (flags, entries) = list.split_at(list.find('(').unwrap_or(list.len()));
    Some((flags.replace("AI", "").replace("AR", ""), entries))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn windows_system_images_allow_shared_reads_but_no_untrusted_writer_or_owner() {
        for source in [
            "O:SYD:P(A;;FA;;;SY)(A;;FA;;;BA)(A;;GRGX;;;BU)(A;;GR;;;WD)".to_owned(),
            format!("O:{TRUSTED_INSTALLER}D:P(A;;FA;;;{TRUSTED_INSTALLER})(A;;GRGX;;;BU)"),
        ] {
            let descriptor: LocalBox<SecurityDescriptor> = source.parse().unwrap();
            check_system(&descriptor).unwrap();
        }
        for source in [
            "O:SYD:P(A;;FA;;;SY)(A;;GW;;;WD)".to_owned(),
            "O:SYD:P(A;;FA;;;SY)(A;;SD;;;BU)".to_owned(),
            "O:SYD:P(A;;FA;;;SY)(A;;WD;;;BU)".to_owned(),
            "O:BUD:P(A;;FA;;;SY)".to_owned(),
        ] {
            let descriptor: LocalBox<SecurityDescriptor> = source.parse().unwrap();
            assert!(check_system(&descriptor).is_err(), "{source}");
        }
        let image =
            std::path::PathBuf::from(winsafe::GetSystemDirectory().unwrap()).join("hostname.exe");
        let held = open_system(&image, false).unwrap();
        assert!(held.metadata().unwrap().is_file());
    }

    #[test]
    fn copied_access_lists_ignore_only_inheritance_bookkeeping() {
        let original = access_list("O:BAG:DDD:(A;ID;FA;;;SY)(A;ID;FA;;;BA)");
        assert_eq!(
            original,
            Some((String::new(), "(A;ID;FA;;;SY)(A;ID;FA;;;BA)"))
        );
        assert_eq!(access_list("D:AI(A;ID;FA;;;SY)(A;ID;FA;;;BA)"), original);
        assert_eq!(access_list("D:ARAI(A;ID;FA;;;SY)(A;ID;FA;;;BA)"), original);
        assert_eq!(access_list("O:BAD:PAI(A;;FA;;;SY)").unwrap().0, "P");
        for changed in [
            "D:PAI(A;ID;FA;;;SY)(A;ID;FA;;;BA)",
            "D:AI(A;ID;FA;;;SY)",
            "D:AI(A;ID;FA;;;SY)(A;ID;FA;;;WD)",
            "D:AI(A;ID;FA;;;SY)(A;;FA;;;BA)",
        ] {
            assert_ne!(access_list(changed), original, "{changed}");
        }
        assert_ne!(access_list("D:NO_ACCESS_CONTROL"), access_list("D:"));
    }

    #[test]
    fn private_state_rejects_broad_access_and_protects_new_children() {
        let root = assert_fs::TempDir::new().unwrap();
        let state = root.path().join("state");
        std::fs::create_dir(&state).unwrap();
        make_private(&state).unwrap();
        check_private(&state).unwrap();
        let child = state.join("data.json");
        std::fs::write(&child, "Acme").unwrap();
        check_private(&child).unwrap();
        let mut file = open(&child, true).unwrap();
        let sid = current_sid().unwrap();
        let broad: LocalBox<SecurityDescriptor> =
            format!("D:P(A;;FA;;;{sid})(A;;FR;;;WD)").parse().unwrap();
        wrappers::SetSecurityInfo(
            &mut file,
            SeObjectType::SE_FILE_OBJECT,
            SecurityInformation::Dacl | SecurityInformation::ProtectedDacl,
            None,
            None,
            broad.dacl(),
            None,
        )
        .unwrap();
        assert!(check_private(&child).is_err());
        assert_eq!(std::fs::read_to_string(&child).unwrap(), "Acme");
        make_private(&child).unwrap();
        check_private(&child).unwrap();
    }
}
