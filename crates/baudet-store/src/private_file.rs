use std::io;
use std::path::Path;
use tempfile::NamedTempFile;

/// Write and sync a private sibling file before replacing the destination.
pub fn replace<T>(path: &Path, write: impl FnOnce(&mut NamedTempFile) -> io::Result<T>) -> io::Result<T> {
    let parent = path.parent().filter(|parent| !parent.as_os_str().is_empty()).unwrap_or(Path::new("."));
    let mut temporary = create(parent)?;
    let result = write(&mut temporary)?;
    temporary.as_file().sync_all()?;
    persist(temporary, path)?;
    Ok(result)
}

#[cfg(not(windows))]
fn create(parent: &Path) -> io::Result<NamedTempFile> {
    // tempfile creates regular files with mode 0600 on Unix.
    NamedTempFile::new_in(parent)
}

#[cfg(not(windows))]
fn persist(temporary: NamedTempFile, path: &Path) -> io::Result<()> {
    temporary.persist(path).map(drop).map_err(|error| error.error)
}

#[cfg(windows)]
fn persist(mut temporary: NamedTempFile, path: &Path) -> io::Result<()> {
    use std::{
        os::windows::{ffi::OsStrExt, io::AsRawHandle},
        ptr,
    };
    use windows_sys::Win32::Storage::FileSystem::{FileRenameInfoEx, SetFileInformationByHandle, FILE_RENAME_INFO};

    let name: Vec<u16> = std::path::absolute(path)?.as_os_str().encode_wide().chain([0]).collect();
    // FileNameLength excludes the NUL, but the filename buffer must contain it.
    let name_bytes = size_of_val(&name[..name.len() - 1]);
    let bytes = size_of_val(name.as_slice());
    let offset = std::mem::offset_of!(FILE_RENAME_INFO, FileName);
    let buffer_len = (offset + bytes).max(size_of::<FILE_RENAME_INFO>());
    let mut buffer = vec![FILE_RENAME_INFO::default(); buffer_len.div_ceil(size_of::<FILE_RENAME_INFO>())];
    // Replace the directory entry even when a transcript still holds the old file open.
    const REPLACE_IF_EXISTS: u32 = 1;
    const POSIX_SEMANTICS: u32 = 2;
    buffer[0].Anonymous.Flags = REPLACE_IF_EXISTS | POSIX_SEMANTICS;
    buffer[0].FileNameLength = u32::try_from(name_bytes).map_err(io::Error::other)?;
    let buffer_ptr = buffer.as_mut_ptr().cast::<u8>();
    let buffer_size = u32::try_from(buffer.len() * size_of::<FILE_RENAME_INFO>()).map_err(io::Error::other)?;
    let status = unsafe {
        ptr::copy_nonoverlapping(name.as_ptr().cast::<u8>(), buffer_ptr.add(offset), bytes);
        SetFileInformationByHandle(
            temporary.as_file().as_raw_handle(),
            FileRenameInfoEx,
            buffer_ptr.cast(),
            buffer_size,
        )
    };
    if status == 0 {
        return Err(io::Error::last_os_error());
    }
    temporary.disable_cleanup(true);
    Ok(())
}

#[cfg(windows)]
fn create(parent: &Path) -> io::Result<NamedTempFile> {
    use std::os::windows::{ffi::OsStrExt, io::FromRawHandle};
    use std::ptr::null_mut;
    use windows_sys::Win32::Foundation::{LocalFree, GENERIC_READ, GENERIC_WRITE, INVALID_HANDLE_VALUE};
    use windows_sys::Win32::Security::{
        Authorization::{ConvertStringSecurityDescriptorToSecurityDescriptorW, SDDL_REVISION_1},
        SECURITY_ATTRIBUTES,
    };
    use windows_sys::Win32::Storage::FileSystem::{
        CreateFileW, CREATE_NEW, DELETE, FILE_ATTRIBUTE_NORMAL, FILE_SHARE_DELETE, FILE_SHARE_READ, FILE_SHARE_WRITE,
    };

    let parent = parent.canonicalize()?;
    // A protected ACL grants access to the owner and SYSTEM from creation.
    let sddl: Vec<u16> = "D:P(A;;FA;;;OW)(A;;FA;;;SY)".encode_utf16().chain([0]).collect();
    let mut descriptor = null_mut();
    if unsafe {
        ConvertStringSecurityDescriptorToSecurityDescriptorW(
            sddl.as_ptr(),
            SDDL_REVISION_1,
            &mut descriptor,
            null_mut(),
        )
    } == 0
    {
        return Err(io::Error::last_os_error());
    }
    let attributes = SECURITY_ATTRIBUTES {
        nLength: size_of::<SECURITY_ATTRIBUTES>() as u32,
        lpSecurityDescriptor: descriptor,
        bInheritHandle: 0,
    };
    let result = tempfile::Builder::new().make_in(parent, |path| {
        let name: Vec<u16> = path.as_os_str().encode_wide().chain([0]).collect();
        let handle = unsafe {
            CreateFileW(
                name.as_ptr(),
                GENERIC_READ | GENERIC_WRITE | DELETE,
                FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE,
                &attributes,
                CREATE_NEW,
                FILE_ATTRIBUTE_NORMAL,
                null_mut(),
            )
        };
        if handle == INVALID_HANDLE_VALUE {
            Err(io::Error::last_os_error())
        } else {
            Ok(unsafe { std::fs::File::from_raw_handle(handle) })
        }
    });
    unsafe { LocalFree(descriptor) };
    result
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{fs, io::Write};

    #[cfg(unix)]
    #[test]
    fn given_a_replacement_in_progress_when_the_file_is_opened_then_it_is_already_private() {
        use std::os::unix::fs::PermissionsExt;

        let dir = tempfile::tempdir().unwrap();
        let target = dir.path().join("state");
        replace(&target, |file| {
            assert_eq!(file.path().parent(), Some(dir.path()));
            assert_eq!(file.as_file().metadata()?.permissions().mode() & 0o777, 0o600);
            file.write_all(b"replacement")
        })
        .unwrap();
        assert_eq!(fs::read(target).unwrap(), b"replacement");
    }

    #[cfg(windows)]
    #[test]
    fn given_a_temporary_file_when_its_acl_is_read_before_writing_then_parent_grants_are_excluded() {
        use std::{os::windows::io::AsRawHandle, ptr::null_mut};
        use windows_sys::Win32::{
            Foundation::{LocalFree, ERROR_SUCCESS},
            Security::{
                Authorization::{GetSecurityInfo, SE_FILE_OBJECT},
                GetSecurityDescriptorControl, DACL_SECURITY_INFORMATION, SE_DACL_PROTECTED,
            },
        };

        let dir = tempfile::tempdir().unwrap();
        let file = create(dir.path()).unwrap();
        let mut descriptor = null_mut();
        let mut acl = null_mut();
        let status = unsafe {
            GetSecurityInfo(
                file.as_file().as_raw_handle(),
                SE_FILE_OBJECT,
                DACL_SECURITY_INFORMATION,
                null_mut(),
                null_mut(),
                &mut acl,
                null_mut(),
                &mut descriptor,
            )
        };
        assert_eq!(status, ERROR_SUCCESS);
        assert!(!acl.is_null());
        let mut control = 0;
        let mut revision = 0;
        let (ok, ace_count) = unsafe {
            let ok = GetSecurityDescriptorControl(descriptor, &mut control, &mut revision);
            let count = (*acl).AceCount;
            LocalFree(descriptor);
            (ok, count)
        };
        assert_ne!(ok, 0);
        assert_ne!(control & SE_DACL_PROTECTED, 0);
        assert_eq!(ace_count, 2);
    }

    #[test]
    fn given_a_destination_that_cannot_be_replaced_when_saving_then_only_the_temporary_file_is_removed() {
        let dir = tempfile::tempdir().unwrap();
        let target = dir.path().join("state");
        fs::create_dir(&target).unwrap();
        fs::write(target.join("original"), b"keep").unwrap();

        assert!(replace(&target, |file| file.write_all(b"replacement")).is_err());

        assert_eq!(fs::read(target.join("original")).unwrap(), b"keep");
        assert_eq!(fs::read_dir(dir.path()).unwrap().count(), 1);
    }

    #[test]
    fn given_an_open_destination_when_replacing_then_new_readers_see_only_the_replacement() {
        use std::io::Read;

        let dir = tempfile::tempdir().unwrap();
        let target = dir.path().join("state");
        fs::write(&target, b"original").unwrap();
        let mut reader = fs::File::open(&target).unwrap();
        replace(&target, |file| file.write_all(b"replacement")).unwrap();

        let mut original = Vec::new();
        reader.read_to_end(&mut original).unwrap();
        assert_eq!(original, b"original");
        assert_eq!(fs::read(target).unwrap(), b"replacement");
    }
}
