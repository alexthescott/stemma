//! Copy-on-write file clones: the copy shares the original's disk blocks until either changes.
//! Never a hard link or a symlink, which would let an edit to one change the other.
//! Why: docs/decisions/2026-12-13-store-clone-file-objects.md.

use std::io;
use std::path::Path;

/// What [`clone_file`] did.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Cloned {
    /// `dst` now exists and shares blocks with `src`.
    Yes,
    /// This file system, or this pair of places (two volumes), cannot clone. Nothing was created.
    Unsupported,
}

/// Clones `src` to `dst`, which must not exist yet. On any failure `dst` is left absent.
/// Errors are kept for what a caller must report (`src` unreadable, `dst` already there);
/// everything that only means "can't clone here" is [`Cloned::Unsupported`].
pub fn clone_file(src: &Path, dst: &Path) -> io::Result<Cloned> {
    if std::env::var_os(DISABLE_ENV).is_some() {
        return Ok(Cloned::Unsupported);
    }
    let meta = std::fs::symlink_metadata(src)?;
    if !meta.file_type().is_file() {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "only a regular file can be cloned",
        ));
    }
    if std::fs::symlink_metadata(dst).is_ok() {
        return Err(io::Error::new(
            io::ErrorKind::AlreadyExists,
            "clone destination exists",
        ));
    }
    let out = imp::clone(src, dst);
    match out {
        Ok(Cloned::Yes) => Ok(Cloned::Yes),
        Ok(Cloned::Unsupported) => {
            let _ = std::fs::remove_file(dst);
            Ok(Cloned::Unsupported)
        }
        Err(e) => {
            let _ = std::fs::remove_file(dst);
            Err(e)
        }
    }
}

/// Set (to anything) to make every clone report `Unsupported`: tests of the chunk fallback.
pub const DISABLE_ENV: &str = "STEMMA_NO_CLONES";

/// The failures that mean "not here", as opposed to a real I/O error.
#[cfg(unix)]
fn not_here(e: &io::Error) -> bool {
    matches!(
        e.raw_os_error(),
        Some(
            libc::EXDEV | libc::ENOTSUP | libc::EINVAL | libc::ENOSYS | libc::ENOTTY | libc::EPERM
        )
    ) || e.raw_os_error() == Some(libc::EOPNOTSUPP)
}

#[cfg(target_os = "macos")]
mod imp {
    use super::{not_here, Cloned};
    use std::ffi::CString;
    use std::io;
    use std::os::unix::ffi::OsStrExt;
    use std::path::Path;

    /// `<sys/clonefile.h>`; not exported by the libc crate.
    const CLONE_NOFOLLOW: u32 = 0x0001;

    pub fn clone(src: &Path, dst: &Path) -> io::Result<Cloned> {
        let cstr = |p: &Path| {
            CString::new(p.as_os_str().as_bytes())
                .map_err(|_| io::Error::new(io::ErrorKind::InvalidInput, "path holds a NUL byte"))
        };
        let (s, d) = (cstr(src)?, cstr(dst)?);
        // CLONE_NOFOLLOW: a symlink swapped in after the check is cloned as a link, then refused
        // by the caller's regular-file check on the result.
        // SAFETY: both pointers are NUL-terminated strings that outlive the call.
        let rc = unsafe { libc::clonefile(s.as_ptr(), d.as_ptr(), CLONE_NOFOLLOW) };
        if rc == 0 {
            return Ok(Cloned::Yes);
        }
        let e = io::Error::last_os_error();
        if not_here(&e) {
            Ok(Cloned::Unsupported)
        } else {
            Err(e)
        }
    }
}

#[cfg(target_os = "linux")]
mod imp {
    use super::{not_here, Cloned};
    use std::fs::{File, OpenOptions};
    use std::io;
    use std::os::unix::fs::OpenOptionsExt;
    use std::os::unix::io::AsRawFd;
    use std::path::Path;

    pub fn clone(src: &Path, dst: &Path) -> io::Result<Cloned> {
        let from = OpenOptions::new()
            .read(true)
            .custom_flags(libc::O_NOFOLLOW)
            .open(src)?;
        let to: File = OpenOptions::new().write(true).create_new(true).open(dst)?;
        // SAFETY: both descriptors are open for the whole call; FICLONE takes the source fd.
        let rc = unsafe { libc::ioctl(to.as_raw_fd(), libc::FICLONE, from.as_raw_fd()) };
        if rc == 0 {
            return Ok(Cloned::Yes);
        }
        let e = io::Error::last_os_error();
        if not_here(&e) {
            Ok(Cloned::Unsupported)
        } else {
            Err(e)
        }
    }
}

#[cfg(windows)]
mod imp {
    //! ReFS block cloning (Dev Drive). NTFS cannot clone; the volume's flags say which.
    //! Clones go cluster by cluster: the destination is sized first, its sparse and integrity
    //! settings match the source's, and every region starts and ends on a cluster boundary.
    use super::Cloned;
    use std::fs::{File, OpenOptions};
    use std::io;
    use std::os::windows::fs::MetadataExt;
    use std::os::windows::io::AsRawHandle;
    use std::path::Path;
    use windows_sys::Win32::Foundation::HANDLE;
    use windows_sys::Win32::Storage::FileSystem::{
        FileEndOfFileInfo, GetVolumeInformationByHandleW, SetFileInformationByHandle,
        FILE_END_OF_FILE_INFO,
    };
    use windows_sys::Win32::System::Ioctl::{
        DUPLICATE_EXTENTS_DATA, FSCTL_DUPLICATE_EXTENTS_TO_FILE, FSCTL_GET_INTEGRITY_INFORMATION,
        FSCTL_GET_INTEGRITY_INFORMATION_BUFFER, FSCTL_SET_INTEGRITY_INFORMATION,
        FSCTL_SET_INTEGRITY_INFORMATION_BUFFER, FSCTL_SET_SPARSE,
    };
    use windows_sys::Win32::System::SystemServices::FILE_SUPPORTS_BLOCK_REFCOUNTING;
    use windows_sys::Win32::System::IO::DeviceIoControl;

    const FILE_ATTRIBUTE_SPARSE_FILE: u32 = 0x200;
    /// One FSCTL may move less than 4 GiB; a multiple of every cluster size.
    const MAX_REGION: u64 = 1 << 31;

    fn handle(f: &File) -> HANDLE {
        f.as_raw_handle() as HANDLE
    }

    fn dword(n: usize) -> io::Result<u32> {
        u32::try_from(n).map_err(|_| io::Error::other("a buffer longer than 4 GiB"))
    }

    fn signed(n: u64) -> io::Result<i64> {
        i64::try_from(n).map_err(|_| io::Error::other("an offset past 8 EiB"))
    }

    fn ioctl(f: &File, code: u32, input: &[u8], output: &mut [u8]) -> io::Result<()> {
        let (input_len, output_len) = (dword(input.len())?, dword(output.len())?);
        let mut returned = 0u32;
        // SAFETY: the buffers are valid for the lengths given and outlive the synchronous call.
        let ok = unsafe {
            DeviceIoControl(
                handle(f),
                code,
                input.as_ptr().cast(),
                input_len,
                output.as_mut_ptr().cast(),
                output_len,
                &mut returned,
                std::ptr::null_mut(),
            )
        };
        if ok == 0 {
            Err(io::Error::last_os_error())
        } else {
            Ok(())
        }
    }

    fn as_bytes<T>(v: &T) -> &[u8] {
        // SAFETY: plain-old-data structs from windows-sys, read as their own bytes.
        unsafe { std::slice::from_raw_parts((v as *const T).cast(), std::mem::size_of::<T>()) }
    }

    fn can_refcount(f: &File) -> bool {
        let mut flags = 0u32;
        // SAFETY: only the flags out-pointer is asked for; the name buffers are null with size 0.
        let ok = unsafe {
            GetVolumeInformationByHandleW(
                handle(f),
                std::ptr::null_mut(),
                0,
                std::ptr::null_mut(),
                std::ptr::null_mut(),
                &mut flags,
                std::ptr::null_mut(),
                0,
            )
        };
        ok != 0 && flags & FILE_SUPPORTS_BLOCK_REFCOUNTING != 0
    }

    pub fn clone(src: &Path, dst: &Path) -> io::Result<Cloned> {
        let from = OpenOptions::new().read(true).open(src)?;
        if !can_refcount(&from) {
            return Ok(Cloned::Unsupported);
        }
        let meta = from.metadata()?;
        let len = meta.len();
        let mut integrity = FSCTL_GET_INTEGRITY_INFORMATION_BUFFER::default();
        {
            let size = std::mem::size_of_val(&integrity);
            // SAFETY: the struct is plain data and `size` is its exact length.
            let out =
                unsafe { std::slice::from_raw_parts_mut((&raw mut integrity).cast::<u8>(), size) };
            if ioctl(&from, FSCTL_GET_INTEGRITY_INFORMATION, &[], out).is_err() {
                return Ok(Cloned::Unsupported);
            }
        }
        let cluster = u64::from(integrity.ClusterSizeInBytes.max(4096));
        let to = OpenOptions::new()
            .read(true)
            .write(true)
            .create_new(true)
            .open(dst)?;
        let fail = |_: io::Error| -> io::Result<Cloned> { Ok(Cloned::Unsupported) };
        if meta.file_attributes() & FILE_ATTRIBUTE_SPARSE_FILE != 0 {
            if let Err(e) = ioctl(&to, FSCTL_SET_SPARSE, &[], &mut [0u8; 0]) {
                return fail(e);
            }
        }
        let set = FSCTL_SET_INTEGRITY_INFORMATION_BUFFER {
            ChecksumAlgorithm: integrity.ChecksumAlgorithm,
            Reserved: 0,
            Flags: integrity.Flags,
        };
        if let Err(e) = ioctl(
            &to,
            FSCTL_SET_INTEGRITY_INFORMATION,
            as_bytes(&set),
            &mut [0u8; 0],
        ) {
            return fail(e);
        }
        let eof = FILE_END_OF_FILE_INFO {
            EndOfFile: signed(len)?,
        };
        let eof_len = dword(std::mem::size_of::<FILE_END_OF_FILE_INFO>())?;
        // SAFETY: `eof` is the struct this information class expects, passed with its size.
        let sized = unsafe {
            SetFileInformationByHandle(
                handle(&to),
                FileEndOfFileInfo,
                (&raw const eof).cast(),
                eof_len,
            )
        };
        if sized == 0 {
            return fail(io::Error::last_os_error());
        }
        let whole = len.div_ceil(cluster) * cluster;
        let mut at = 0u64;
        while at < whole {
            let n = (whole - at).min(MAX_REGION);
            let region = DUPLICATE_EXTENTS_DATA {
                FileHandle: handle(&from),
                SourceFileOffset: signed(at)?,
                TargetFileOffset: signed(at)?,
                ByteCount: signed(n)?,
            };
            if let Err(e) = ioctl(
                &to,
                FSCTL_DUPLICATE_EXTENTS_TO_FILE,
                as_bytes(&region),
                &mut [0u8; 0],
            ) {
                return fail(e);
            }
            at += n;
        }
        if to.metadata()?.len() != len {
            return Ok(Cloned::Unsupported);
        }
        Ok(Cloned::Yes)
    }
}

#[cfg(not(any(target_os = "macos", target_os = "linux", windows)))]
mod imp {
    use super::Cloned;
    use std::io;
    use std::path::Path;

    pub fn clone(_src: &Path, _dst: &Path) -> io::Result<Cloned> {
        Ok(Cloned::Unsupported)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_clone_is_independent_of_its_source_or_is_not_made() {
        let d = tempfile::tempdir().unwrap();
        let (src, dst) = (d.path().join("a.wav"), d.path().join("b.wav"));
        std::fs::write(&src, b"original bytes").unwrap();
        match clone_file(&src, &dst).unwrap() {
            Cloned::Yes => {
                assert_eq!(std::fs::read(&dst).unwrap(), b"original bytes");
                std::fs::write(&src, b"edited in place").unwrap();
                assert_eq!(std::fs::read(&dst).unwrap(), b"original bytes");
            }
            Cloned::Unsupported => assert!(!dst.exists(), "nothing is left behind"),
        }
    }

    #[test]
    fn an_existing_destination_or_a_symlink_source_is_refused() {
        let d = tempfile::tempdir().unwrap();
        let (src, dst) = (d.path().join("a"), d.path().join("b"));
        std::fs::write(&src, b"x").unwrap();
        std::fs::write(&dst, b"y").unwrap();
        assert!(clone_file(&src, &dst).is_err());
        assert_eq!(std::fs::read(&dst).unwrap(), b"y");
        #[cfg(unix)]
        {
            let link = d.path().join("link");
            std::os::unix::fs::symlink(&src, &link).unwrap();
            assert!(clone_file(&link, &d.path().join("c")).is_err());
        }
    }

    /// The test machine's temp folder is APFS on every supported Mac.
    #[cfg(target_os = "macos")]
    #[test]
    fn apfs_clones() {
        let d = tempfile::tempdir().unwrap();
        let src = d.path().join("a");
        std::fs::write(&src, vec![7u8; 1 << 20]).unwrap();
        if std::env::var_os(DISABLE_ENV).is_none() {
            assert_eq!(clone_file(&src, &d.path().join("b")).unwrap(), Cloned::Yes);
        }
    }
}
