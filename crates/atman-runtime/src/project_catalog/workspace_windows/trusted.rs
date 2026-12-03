//! Windows counterpart of the workspace writer's trusted configuration boundary.

use std::{
    fs::File,
    io,
    mem::{MaybeUninit, size_of},
    os::windows::io::{AsRawHandle, FromRawHandle, OwnedHandle},
    path::Path,
    ptr::{addr_of, null_mut},
};
use windows_sys::Win32::{
    Foundation::{GENERIC_ALL, GENERIC_WRITE, LocalFree},
    Security::{
        ACCESS_ALLOWED_ACE, ACE_HEADER, ACL_SIZE_INFORMATION, AclSizeInformation,
        Authorization::{GetSecurityInfo, SE_FILE_OBJECT},
        DACL_SECURITY_INFORMATION, EqualSid, GetAce, GetAclInformation, GetTokenInformation,
        INHERIT_ONLY_ACE, IsWellKnownSid, OWNER_SECURITY_INFORMATION, PSID, TOKEN_QUERY,
        TOKEN_USER, TokenUser, WinBuiltinAdministratorsSid, WinLocalSystemSid,
    },
    Storage::FileSystem::{
        DELETE, FILE_APPEND_DATA, FILE_DELETE_CHILD, FILE_WRITE_ATTRIBUTES, FILE_WRITE_DATA,
        FILE_WRITE_EA, WRITE_DAC, WRITE_OWNER,
    },
    System::{
        SystemServices::{
            ACCESS_ALLOWED_ACE_TYPE, ACCESS_ALLOWED_CALLBACK_ACE_TYPE,
            ACCESS_ALLOWED_CALLBACK_OBJECT_ACE_TYPE, ACCESS_ALLOWED_OBJECT_ACE_TYPE,
        },
        Threading::{GetCurrentProcess, OpenProcessToken},
    },
};

use super::{BrowseError, file_information, open_locked};

const MUTATION: u32 = GENERIC_ALL
    | GENERIC_WRITE
    | DELETE
    | WRITE_DAC
    | WRITE_OWNER
    | FILE_APPEND_DATA
    | FILE_DELETE_CHILD
    | FILE_WRITE_ATTRIBUTES
    | FILE_WRITE_DATA
    | FILE_WRITE_EA;

pub(super) fn project_configuration(
    directory: &File,
    path: &Path,
) -> Result<Vec<File>, BrowseError> {
    let user = process_user().map_err(|_| BrowseError::InvalidPolicy)?;
    require_trusted(directory, user.sid()).map_err(|_| BrowseError::InvalidPolicy)?;
    let base = path.join(".atman");
    let Some(settings) = open_optional(&base, true)? else {
        return Ok(vec![]);
    };
    require_trusted(&settings, user.sid()).map_err(|_| BrowseError::InvalidPolicy)?;
    let config = open_optional(&base.join("config.toml"), false)?;
    if let Some(config) = &config {
        let info = file_information(config).map_err(|_| BrowseError::Changed)?;
        let directory = file_information(&settings).map_err(|_| BrowseError::Changed)?;
        if info.nNumberOfLinks != 1 || info.dwVolumeSerialNumber != directory.dwVolumeSerialNumber {
            return Err(BrowseError::InvalidPolicy);
        }
        require_trusted(config, user.sid()).map_err(|_| BrowseError::InvalidPolicy)?;
    }
    Ok(std::iter::once(settings).chain(config).collect())
}

fn open_optional(path: &Path, directory: bool) -> Result<Option<File>, BrowseError> {
    match open_locked(path, directory) {
        Ok(file) => Ok(Some(file)),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(None),
        Err(_) => Err(BrowseError::InvalidPolicy),
    }
}

struct ProcessUser(Vec<usize>);

impl ProcessUser {
    fn sid(&self) -> PSID {
        // SAFETY: GetTokenInformation initializes a TOKEN_USER and stores the SID in this buffer.
        unsafe {
            self.0
                .as_ptr()
                .cast::<TOKEN_USER>()
                .as_ref()
                .unwrap()
                .User
                .Sid
        }
    }
}

fn process_user() -> io::Result<ProcessUser> {
    let mut handle = null_mut();
    // SAFETY: the current process pseudo-handle is valid and OpenProcessToken initializes handle on success.
    let token = unsafe {
        if OpenProcessToken(GetCurrentProcess(), TOKEN_QUERY, &mut handle) == 0 {
            return Err(io::Error::last_os_error());
        }
        OwnedHandle::from_raw_handle(handle)
    };
    let mut size = 0;
    // SAFETY: a null output with length zero requests the needed buffer size.
    unsafe {
        GetTokenInformation(token.as_raw_handle(), TokenUser, null_mut(), 0, &mut size);
    }
    if (size as usize) < size_of::<TOKEN_USER>() || size > 4096 {
        return Err(io::Error::from(io::ErrorKind::InvalidData));
    }
    let mut user = vec![0usize; (size as usize).div_ceil(size_of::<usize>())];
    // SAFETY: the buffer is aligned for TOKEN_USER, stays in place and holds at least size bytes.
    if unsafe {
        GetTokenInformation(
            token.as_raw_handle(),
            TokenUser,
            user.as_mut_ptr().cast(),
            size,
            &mut size,
        )
    } == 0
    {
        return Err(io::Error::last_os_error());
    }
    Ok(ProcessUser(user))
}

struct SecurityDescriptor(*mut std::ffi::c_void);

impl Drop for SecurityDescriptor {
    fn drop(&mut self) {
        // SAFETY: GetSecurityInfo allocated the descriptor with LocalAlloc.
        unsafe {
            LocalFree(self.0);
        }
    }
}

fn require_trusted(file: &File, user: PSID) -> io::Result<()> {
    let unauthorised = || io::Error::from(io::ErrorKind::PermissionDenied);
    let (mut owner, mut acl, mut descriptor) = (null_mut(), null_mut(), null_mut());
    // SAFETY: the handle is borrowed and all requested output pointers have the Win32 types.
    let status = unsafe {
        GetSecurityInfo(
            file.as_raw_handle(),
            SE_FILE_OBJECT,
            OWNER_SECURITY_INFORMATION | DACL_SECURITY_INFORMATION,
            &mut owner,
            null_mut(),
            &mut acl,
            null_mut(),
            &mut descriptor,
        )
    };
    if status != 0 {
        return Err(io::Error::from_raw_os_error(status as i32));
    }
    let _descriptor = SecurityDescriptor(descriptor);
    let trusted_sid = |sid: PSID| {
        // SAFETY: SIDs are borrowed from a live security descriptor, ACE or process token buffer.
        !sid.is_null()
            && unsafe {
                EqualSid(sid, user) != 0
                    || IsWellKnownSid(sid, WinLocalSystemSid) != 0
                    || IsWellKnownSid(sid, WinBuiltinAdministratorsSid) != 0
            }
    };
    if acl.is_null() || !trusted_sid(owner) {
        return Err(unauthorised());
    }
    let mut information = MaybeUninit::<ACL_SIZE_INFORMATION>::uninit();
    // SAFETY: GetAclInformation initializes the fixed-size information for the live ACL.
    let information = unsafe {
        if GetAclInformation(
            acl,
            information.as_mut_ptr().cast(),
            size_of::<ACL_SIZE_INFORMATION>() as u32,
            AclSizeInformation,
        ) == 0
        {
            return Err(io::Error::last_os_error());
        }
        information.assume_init()
    };
    for index in 0..information.AceCount {
        let mut entry = null_mut();
        // SAFETY: GetAce returns a borrowed ACE within the live ACL allocation.
        let header = unsafe {
            if GetAce(acl, index, &mut entry) == 0 || entry.is_null() {
                return Err(unauthorised());
            }
            &*entry.cast::<ACE_HEADER>()
        };
        if u32::from(header.AceFlags) & INHERIT_ONLY_ACE != 0 {
            continue;
        }
        let kind = u32::from(header.AceType);
        if !matches!(
            kind,
            ACCESS_ALLOWED_ACE_TYPE
                | ACCESS_ALLOWED_OBJECT_ACE_TYPE
                | ACCESS_ALLOWED_CALLBACK_ACE_TYPE
                | ACCESS_ALLOWED_CALLBACK_OBJECT_ACE_TYPE
        ) {
            continue;
        }
        if usize::from(header.AceSize) < size_of::<ACCESS_ALLOWED_ACE>() {
            return Err(unauthorised());
        }
        let ace = entry.cast::<ACCESS_ALLOWED_ACE>();
        // SAFETY: these ACE kinds share the header and access mask at the start of the record.
        if unsafe { (*ace).Mask } & MUTATION == 0 {
            continue;
        }
        // Only a standard allow ACE carries its SID at SidStart.
        if kind != ACCESS_ALLOWED_ACE_TYPE
            || !trusted_sid(unsafe { addr_of!((*ace).SidStart).cast_mut().cast() })
        {
            return Err(unauthorised());
        }
    }
    Ok(())
}
