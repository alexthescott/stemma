//! The places a store could live: the drives and folders a person might pick on the first-run
//! page, and what they need to know to pick well. A store on a USB drive is the safest (the
//! computer's own disk can fill up or be wiped with the computer), exFAT and FAT drives are not
//! safe at all (no reliable fsync or rename), and the page says so.

use std::path::{Path, PathBuf};

/// One place to put a store.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Volume {
    /// What to call it: the drive's name, `C:`, or `this computer`.
    pub name: String,
    pub path: PathBuf,
    pub total: u64,
    pub free: u64,
    /// The file system, where the system says (`apfs`, `ntfs`, `ext4`, `exfat`).
    pub fs: Option<String>,
    /// On the same disk as this person's home folder, so it fills up with their other things and
    /// goes with the computer.
    pub internal: bool,
}

/// Why a file system must not hold a store, or `None` when it may.
pub fn unsuitable(fs: &str) -> Option<&'static str> {
    match fs.to_ascii_lowercase().as_str() {
        "exfat" | "msdos" | "vfat" | "fat" | "fat32" | "fat16" => Some(
            "this drive is formatted as exFAT or FAT, which can lose files if the power fails or the drive is pulled out. Format it as APFS or Mac OS Extended (Mac), NTFS (Windows) or ext4 (Linux) and try again.",
        ),
        _ => None,
    }
}

/// The file system holding `path`, from the mount table: the mount whose folder contains `path`
/// and is deepest. `mounts` is `mount` output on macOS and `/proc/mounts` on Linux.
pub fn fs_from_mounts(mounts: &str, path: &Path) -> Option<String> {
    mount_holding(mounts, path).map(|m| m.fs)
}

/// Whether the mount holding `path` ignores who owns its files (`noowners` in macOS `mount`
/// output, "Owners: Disabled" in `diskutil info`). macOS mounts external drives that way unless
/// told otherwise, and then every account on the computer sees every file there as its own, so
/// owner-only modes protect nothing. `None` when no mount holds `path`.
pub fn ignores_ownership_from_mounts(mounts: &str, path: &Path) -> Option<bool> {
    mount_holding(mounts, path).map(|m| m.options.iter().any(|o| o == "noowners"))
}

struct Mount {
    point: PathBuf,
    fs: String,
    options: Vec<String>,
}

/// The mount whose folder contains `path` and is deepest.
fn mount_holding(mounts: &str, path: &Path) -> Option<Mount> {
    let mut best: Option<(usize, Mount)> = None;
    for m in mounts.lines().filter_map(parse_mount_line) {
        if path.starts_with(&m.point) {
            let depth = m.point.components().count();
            if best.as_ref().is_none_or(|(d, _)| depth >= *d) {
                best = Some((depth, m));
            }
        }
    }
    best.map(|(_, m)| m)
}

/// `/dev/disk4s1 on /Volumes/My Drive (exfat, local, nodev)` (macOS) or
/// `/dev/sda1 /media/pi/My\040Drive ext4 rw 0 0` (Linux).
fn parse_mount_line(line: &str) -> Option<Mount> {
    if let Some((_, rest)) = line.split_once(" on ") {
        let (point, tail) = rest.rsplit_once(" (")?;
        let mut parts = tail.trim_end_matches(')').split(',').map(str::trim);
        let fs = parts.next()?.to_owned();
        return (!fs.is_empty()).then(|| Mount {
            point: PathBuf::from(point),
            fs,
            options: parts.map(str::to_owned).collect(),
        });
    }
    let mut fields = line.split_whitespace();
    let (_dev, point, fs) = (fields.next()?, fields.next()?, fields.next()?);
    Some(Mount {
        point: PathBuf::from(point.replace("\\040", " ")),
        fs: fs.to_owned(),
        options: fields
            .next()
            .map(|o| o.split(',').map(str::to_owned).collect())
            .unwrap_or_default(),
    })
}

/// `mount` output on macOS, `/proc/mounts` on Linux, `None` elsewhere.
fn mount_table() -> Option<String> {
    if cfg!(target_os = "macos") {
        let out = std::process::Command::new("mount").output().ok()?;
        Some(String::from_utf8_lossy(&out.stdout).into_owned())
    } else if cfg!(target_os = "linux") {
        std::fs::read_to_string("/proc/mounts").ok()
    } else {
        None
    }
}

/// The file system holding `path`, where this system will say.
pub fn filesystem_of(path: &Path) -> Option<String> {
    fs_from_mounts(&mount_table()?, path)
}

/// Whether the volume holding `path` ignores file ownership (macOS only; `None` elsewhere, or
/// when the system will not say).
pub fn ignores_ownership(path: &Path) -> Option<bool> {
    if !cfg!(target_os = "macos") {
        return None;
    }
    ignores_ownership_from_mounts(&mount_table()?, path)
}

/// Whether `path` is on the same disk as the home folder.
pub fn is_internal(path: &Path) -> bool {
    let home = super::home_dir();
    same_disk(path, &home)
}

#[cfg(unix)]
fn same_disk(a: &Path, b: &Path) -> bool {
    use std::os::unix::fs::MetadataExt;
    match (std::fs::metadata(a), std::fs::metadata(b)) {
        (Ok(a), Ok(b)) => a.dev() == b.dev(),
        _ => false,
    }
}

#[cfg(windows)]
fn same_disk(a: &Path, b: &Path) -> bool {
    use std::path::Component;
    let drive = |p: &Path| {
        p.canonicalize()
            .ok()
            .and_then(|p| match p.components().next() {
                Some(Component::Prefix(prefix)) => {
                    Some(prefix.as_os_str().to_string_lossy().to_ascii_uppercase())
                }
                _ => None,
            })
    };
    matches!((drive(a), drive(b)), (Some(a), Some(b)) if a == b)
}

/// Whether this person can create files in `path` (macOS lists system volumes such as Recovery
/// that they cannot).
#[cfg(unix)]
fn writable(path: &Path) -> bool {
    use std::os::unix::ffi::OsStrExt;
    std::ffi::CString::new(path.as_os_str().as_bytes())
        // SAFETY: `c` is a valid NUL-terminated string that outlives the call.
        .is_ok_and(|c| unsafe { libc::access(c.as_ptr(), libc::W_OK) } == 0)
}

#[cfg(not(unix))]
fn writable(path: &Path) -> bool {
    std::fs::metadata(path).is_ok_and(|m| !m.permissions().readonly())
}

fn volume(name: String, path: PathBuf) -> Option<Volume> {
    if !writable(&path) {
        return None;
    }
    let space = super::disk_space(&path)?;
    Some(Volume {
        name,
        fs: filesystem_of(&path),
        internal: is_internal(&path),
        total: space.total,
        free: space.free,
        path,
    })
}

fn subfolders(dir: &Path) -> Vec<(String, PathBuf)> {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return Vec::new();
    };
    let mut found: Vec<(String, PathBuf)> = entries
        .flatten()
        // A symlink in /Volumes is the boot disk under another name.
        .filter(|e| e.file_type().is_ok_and(|t| t.is_dir() && !t.is_symlink()))
        .filter_map(|e| Some((e.file_name().into_string().ok()?, e.path())))
        .filter(|(name, _)| !name.starts_with('.'))
        .collect();
    found.sort();
    found
}

/// Where a store could go: each mounted drive, then this computer's own folder.
pub fn candidates() -> Vec<Volume> {
    let mut places: Vec<(String, PathBuf)> = Vec::new();
    if cfg!(target_os = "macos") {
        places.extend(subfolders(Path::new("/Volumes")));
    } else if cfg!(windows) {
        for letter in 'C'..='Z' {
            let root = PathBuf::from(format!("{letter}:\\"));
            if root.is_dir() {
                places.push((format!("{letter}:"), root));
            }
        }
    } else {
        let user = std::env::var("USER").unwrap_or_default();
        for base in [
            format!("/media/{user}"),
            format!("/run/media/{user}"),
            "/mnt".into(),
        ] {
            places.extend(subfolders(Path::new(&base)));
        }
    }
    let mut volumes: Vec<Volume> = places
        .into_iter()
        .filter_map(|(name, path)| volume(name, path))
        // Windows lists the system drive; that is the home disk, offered once below.
        .filter(|v| !v.internal)
        .collect();
    volumes.extend(volume("this computer".into(), super::home_dir()));
    volumes
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_deepest_mount_that_holds_the_path_names_its_file_system() {
        let mac = "/dev/disk3s1s1 on / (apfs, sealed, local, read-only, journaled)\n\
                   /dev/disk3s5 on /System/Volumes/Data (apfs, local, journaled)\n\
                   /dev/disk4s1 on /Volumes/My Music (exfat, local, nodev, nosuid)\n";
        assert_eq!(
            fs_from_mounts(mac, Path::new("/Volumes/My Music/stemma")).as_deref(),
            Some("exfat")
        );
        assert_eq!(
            fs_from_mounts(mac, Path::new("/System/Volumes/Data/Users/a")).as_deref(),
            Some("apfs")
        );
        let linux = "/dev/mmcblk0p2 / ext4 rw 0 0\n/dev/sda1 /media/pi/My\\040Drive ntfs3 rw 0 0\n";
        assert_eq!(
            fs_from_mounts(linux, Path::new("/media/pi/My Drive/x")).as_deref(),
            Some("ntfs3")
        );
        assert_eq!(
            fs_from_mounts(linux, Path::new("/home/pi")).as_deref(),
            Some("ext4")
        );
        assert_eq!(fs_from_mounts("", Path::new("/x")), None);
    }

    #[test]
    fn an_external_drive_mounted_without_owners_is_seen() {
        let mac = "/dev/disk3s1s1 on / (apfs, sealed, local, read-only, journaled)\n\
                   /dev/disk9s1 on /Volumes/Stemma (apfs, local, nodev, nosuid, journaled, noowners)\n\
                   /dev/disk10s1 on /Volumes/Owned (apfs, local, nodev, nosuid, journaled)\n";
        assert_eq!(
            ignores_ownership_from_mounts(mac, Path::new("/Volumes/Stemma/stemma")),
            Some(true)
        );
        assert_eq!(
            ignores_ownership_from_mounts(mac, Path::new("/Volumes/Owned/stemma")),
            Some(false)
        );
        assert_eq!(
            ignores_ownership_from_mounts(mac, Path::new("/Users/a")),
            Some(false)
        );
        let linux = "/dev/sda1 /media/pi/Drive ext4 rw,relatime 0 0\n";
        assert_eq!(
            ignores_ownership_from_mounts(linux, Path::new("/media/pi/Drive/x")),
            Some(false)
        );
        assert_eq!(ignores_ownership_from_mounts("", Path::new("/x")), None);
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn the_home_folder_keeps_its_owners() {
        assert_eq!(ignores_ownership(&super::super::home_dir()), Some(false));
    }

    #[test]
    fn only_the_fat_family_is_refused() {
        for fs in ["exfat", "ExFAT", "msdos", "vfat", "fat32"] {
            assert!(unsuitable(fs).is_some(), "{fs}");
        }
        for fs in [
            "apfs", "hfs", "ntfs", "ntfs3", "ext4", "btrfs", "xfs", "fuseblk",
        ] {
            assert!(unsuitable(fs).is_none(), "{fs}");
        }
    }

    #[test]
    fn the_home_folder_is_on_the_computers_own_disk() {
        let home = super::super::home_dir();
        if home.is_dir() {
            assert!(is_internal(&home));
        }
        assert!(!is_internal(Path::new("/nowhere/at/all")));
    }
}
