// SPDX-License-Identifier: GPL-3.0-only

//! Network shares (Samba/SMB, NFS and SFTP): addresses, the saved-shares file, and telling network
//! mounts apart from local ones. Pure logic, no GIO, so it can be tested on its own.

use std::{
    fs, io,
    path::{Path, PathBuf},
};

/// URI schemes GVfs serves for the protocols this applet supports.
const SCHEMES: &[&str] = &["smb", "nfs", "sftp"];

/// Filesystem types of kernel mounts that are network shares.
const NETWORK_FS: &[&str] = &["nfs", "nfs4", "cifs", "smb3", "smbfs"];

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AddressError {
    /// Not an `smb://`, `nfs://` or `sftp://` address with a host.
    Invalid,
    /// `smb://user:secret@host/...`: it would be written to disk in plain text.
    PasswordInAddress,
}

#[must_use]
pub fn is_share_scheme(scheme: &str) -> bool {
    SCHEMES.iter().any(|s| s.eq_ignore_ascii_case(scheme))
}

/// True for anything that looks like `smb://...`, `nfs://...` or `sftp://...`.
#[must_use]
pub fn is_share_uri(text: &str) -> bool {
    text.split_once("://")
        .is_some_and(|(scheme, _)| is_share_scheme(scheme))
}

/// A share address taken apart. Scheme and host are lower case, the path has no trailing slash.
struct Address<'a> {
    scheme: String,
    userinfo: Option<&'a str>,
    /// Host name, with the port when one was given.
    host: String,
    path: &'a str,
}

impl<'a> Address<'a> {
    fn parse(address: &'a str) -> Result<Self, AddressError> {
        let (scheme, rest) = address.split_once("://").ok_or(AddressError::Invalid)?;
        if !is_share_scheme(scheme) {
            return Err(AddressError::Invalid);
        }
        let (authority, path) = rest.find('/').map_or((rest, ""), |i| rest.split_at(i));
        let (userinfo, host) = match authority.rsplit_once('@') {
            // An `@` with nothing in front of it is a typo, not "no user".
            Some(("", _)) => return Err(AddressError::Invalid),
            Some((user, host)) => (Some(user), host),
            None => (None, authority),
        };
        if host.is_empty() || host.starts_with(':') {
            return Err(AddressError::Invalid);
        }
        Ok(Self {
            scheme: scheme.to_ascii_lowercase(),
            userinfo,
            host: host.to_ascii_lowercase(),
            path: path.trim_end_matches('/'),
        })
    }

    fn is_sftp(&self) -> bool {
        self.scheme == "sftp"
    }

    fn to_uri(&self, with_user: bool) -> String {
        let Self {
            scheme, host, path, ..
        } = self;
        match self.userinfo.filter(|_| with_user) {
            Some(user) => format!("{scheme}://{user}@{host}{path}"),
            None => format!("{scheme}://{host}{path}"),
        }
    }
}

/// Clean up what the user typed into "Connect to server".
///
/// # Errors
/// [`AddressError::Invalid`] when it is not an SMB, NFS or SFTP address, and
/// [`AddressError::PasswordInAddress`] when it carries a password.
pub fn normalize(input: &str) -> Result<String, AddressError> {
    let input = input.trim().replace(' ', "%20");
    let address = Address::parse(&input)?;
    if address.userinfo.is_some_and(|user| user.contains(':')) {
        return Err(AddressError::PasswordInAddress);
    }
    Ok(address.to_uri(true))
}

/// What identifies a share regardless of how it was spelled: GVfs may add or drop the user name
/// and a trailing slash in the URI it reports for a mount.
///
/// The one exception is SFTP, where the user name is part of the login: `alice@host` and
/// `bob@host` are different connections.
#[must_use]
pub fn key(uri: &str) -> String {
    Address::parse(uri).map_or_else(
        |_| uri.trim_end_matches('/').to_string(),
        |address| address.to_uri(address.is_sftp()),
    )
}

/// Does a mount whose root is `mount_root` contain `address`? GVfs mounts a whole share (SMB,
/// NFS) or a whole host (SFTP) even when the address points deeper, so
/// `sftp://me@host/home/me/docs` lives inside the mount `sftp://me@host/`.
#[must_use]
pub fn covers(mount_root: &str, address: &str) -> bool {
    let (root, wanted) = (key(mount_root), key(address));
    wanted
        .strip_prefix(&root)
        .is_some_and(|rest| rest.is_empty() || rest.starts_with('/'))
}

/// `smb://nas/Family%20Photos` becomes "Family Photos on nas"; an SFTP login with no path is
/// named like GVfs names it, "alice on host".
#[must_use]
pub fn display_name(uri: &str) -> String {
    let Ok(address) = Address::parse(uri) else {
        return uri.to_string();
    };
    match address.path.rsplit_once('/') {
        Some((_, last)) if !last.is_empty() => {
            format!("{} on {}", last.replace("%20", " "), address.host)
        }
        _ => match address.userinfo.filter(|_| address.is_sftp()) {
            Some(user) => format!("{user} on {}", address.host),
            None => address.host,
        },
    }
}

/// Is this the device column of an `/etc/fstab` entry for a network filesystem?
/// (`//server/share` for CIFS, `server:/export` for NFS.)
#[must_use]
pub fn is_network_device(spec: &str) -> bool {
    spec.starts_with("//") || (!spec.starts_with('/') && spec.contains(":/"))
}

/// `\040`-style escapes used by `/proc/self/mountinfo`.
fn unescape(field: &str) -> String {
    let bytes = field.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        let octal = bytes
            .get(i + 1..i + 4)
            .filter(|_| bytes[i] == b'\\')
            .and_then(|d| std::str::from_utf8(d).ok())
            .and_then(|d| u8::from_str_radix(d, 8).ok());
        if let Some(byte) = octal {
            out.push(byte);
            i += 4;
        } else {
            out.push(bytes[i]);
            i += 1;
        }
    }
    String::from_utf8_lossy(&out).into_owned()
}

/// `(mount point, filesystem type)` for every line of a mountinfo file.
fn parse_mountinfo(text: &str) -> Vec<(PathBuf, String)> {
    text.lines()
        .filter_map(|line| {
            let (before, after) = line.split_once(" - ")?;
            let mount_point = before.split_whitespace().nth(4)?;
            let fs_type = after.split_whitespace().next()?;
            Some((PathBuf::from(unescape(mount_point)), fs_type.to_string()))
        })
        .collect()
}

/// Where the kernel currently has network filesystems mounted.
#[must_use]
pub fn network_mount_points() -> Vec<PathBuf> {
    fs::read_to_string("/proc/self/mountinfo")
        .map(|text| network_mount_points_in(&text))
        .unwrap_or_default()
}

fn network_mount_points_in(mountinfo: &str) -> Vec<PathBuf> {
    parse_mountinfo(mountinfo)
        .into_iter()
        .filter(|(_, fs_type)| NETWORK_FS.contains(&fs_type.as_str()))
        .map(|(mount_point, _)| mount_point)
        .collect()
}

fn config_dir() -> Option<PathBuf> {
    std::env::var_os("XDG_CONFIG_HOME")
        .filter(|p| !p.is_empty())
        .map(PathBuf::from)
        .or_else(|| std::env::var_os("HOME").map(|h| Path::new(&h).join(".config")))
}

fn config_path() -> Option<PathBuf> {
    Some(config_dir()?.join("cosmic-applet-volumes").join("shares"))
}

/// Where the shares were kept before the applet was renamed from `cosmic-ext-applet-volumes`.
fn legacy_config_path() -> Option<PathBuf> {
    Some(
        config_dir()?
            .join("cosmic-ext-applet-volumes")
            .join("shares"),
    )
}

/// The shares the user added (one address per line, `#` for comments), or none when there is no
/// file yet. Falls back to the file from before the rename; the next save writes the new one.
#[must_use]
pub fn load() -> Vec<String> {
    match config_path() {
        Some(p) if p.exists() => load_from(&p),
        _ => legacy_config_path()
            .map(|p| load_from(&p))
            .unwrap_or_default(),
    }
}

/// # Errors
/// Any I/O error while writing the file.
pub fn save(shares: &[String]) -> io::Result<()> {
    let path = config_path().ok_or_else(|| io::Error::other("no config directory"))?;
    save_to(&path, shares)
}

fn load_from(path: &Path) -> Vec<String> {
    let mut shares = Vec::new();
    for line in fs::read_to_string(path).unwrap_or_default().lines() {
        let line = line.trim();
        if line.starts_with('#') {
            continue;
        }
        // Anything that no longer parses (or sneaked a password in) is dropped, not trusted.
        if let Ok(share) = normalize(line)
            && !shares.contains(&share)
        {
            shares.push(share);
        }
    }
    shares
}

fn save_to(path: &Path, shares: &[String]) -> io::Result<()> {
    if let Some(dir) = path.parent() {
        fs::create_dir_all(dir)?;
    }
    let mut text = String::from("# Network shares shown by the Volumes applet, one per line.\n");
    for share in shares {
        text.push_str(share);
        text.push('\n');
    }
    // Write next to the target and rename, so a crash never leaves a half-written list.
    let temp = path.with_extension("tmp");
    fs::write(&temp, text)?;
    fs::rename(temp, path)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn normalizes_what_people_type() {
        for (input, expected) in [
            ("smb://nas/media", "smb://nas/media"),
            ("  SMB://NAS.local/Media/  ", "smb://nas.local/Media"),
            ("nfs://10.0.0.5/export/data", "nfs://10.0.0.5/export/data"),
            ("smb://nas", "smb://nas"),
            ("smb://nas/", "smb://nas"),
            ("smb://alice@nas/media", "smb://alice@nas/media"),
            ("smb://nas:4455/media", "smb://nas:4455/media"),
            ("smb://nas/Family Photos", "smb://nas/Family%20Photos"),
            ("sftp://alice@nas/home/alice", "sftp://alice@nas/home/alice"),
            ("  SFTP://Alice@NAS:2222/  ", "sftp://Alice@nas:2222"),
            ("sftp://nas", "sftp://nas"),
        ] {
            assert_eq!(normalize(input).as_deref(), Ok(expected), "{input:?}");
        }
    }

    #[test]
    fn rejects_other_protocols_and_garbage() {
        for input in [
            "",
            "nas",
            "//nas/share",
            "ftp://nas/x",
            "http://x",
            "smb://",
            "smb:///x",
            "smb://:445/x",
            "file:///tmp",
            "sftp://",
            "sftp:///home",
            "sftp://@nas/x",
            "ssh://nas",
        ] {
            assert_eq!(normalize(input), Err(AddressError::Invalid), "{input:?}");
        }
    }

    #[test]
    fn refuses_passwords_in_addresses() {
        assert_eq!(
            normalize("smb://alice:hunter2@nas/media"),
            Err(AddressError::PasswordInAddress)
        );
        assert_eq!(
            normalize("nfs://a:b@h/x"),
            Err(AddressError::PasswordInAddress)
        );
        assert_eq!(
            normalize("sftp://alice:hunter2@nas/"),
            Err(AddressError::PasswordInAddress)
        );
    }

    #[test]
    fn key_ignores_what_gvfs_adds_or_drops() {
        let saved = key("smb://nas/media");
        assert_eq!(key("smb://alice@nas/media/"), saved);
        assert_eq!(key("SMB://NAS/media"), saved);
        assert_ne!(key("smb://nas/other"), saved);
        assert_ne!(key("nfs://nas/media"), saved);
    }

    #[test]
    fn sftp_users_are_different_logins() {
        assert_ne!(key("sftp://alice@nas/"), key("sftp://bob@nas/"));
        assert_ne!(key("sftp://alice@nas/"), key("sftp://nas/"));
        assert_eq!(key("sftp://alice@NAS/"), key("sftp://alice@nas"));
    }

    #[test]
    fn a_mount_covers_addresses_inside_it() {
        // SFTP mounts the whole host, SMB a share, NFS an export.
        assert!(covers("sftp://me@host/", "sftp://me@host/home/me/docs"));
        assert!(covers("sftp://me@host/", "sftp://me@host"));
        assert!(covers("smb://nas/media/", "smb://nas/media/photos/2024"));
        assert!(covers("smb://u@nas/media/", "smb://nas/media"));
        assert!(covers("nfs://nas/export", "nfs://nas/export/data"));
        // Siblings and prefixes that are not path boundaries do not count.
        assert!(!covers("smb://nas/media", "smb://nas/media2"));
        assert!(!covers("smb://nas/media/photos", "smb://nas/media"));
        assert!(!covers("smb://nas/media", "nfs://nas/media"));
        assert!(!covers("sftp://alice@host/", "sftp://bob@host/home"));
    }

    #[test]
    fn names_shares_for_people() {
        assert_eq!(display_name("smb://nas/media"), "media on nas");
        assert_eq!(
            display_name("smb://nas/Family%20Photos"),
            "Family Photos on nas"
        );
        assert_eq!(
            display_name("nfs://10.0.0.5/export/data"),
            "data on 10.0.0.5"
        );
        assert_eq!(display_name("smb://nas"), "nas");
        assert_eq!(display_name("sftp://alice@nas/"), "alice on nas");
        assert_eq!(
            display_name("sftp://alice@nas/home/alice/docs"),
            "docs on nas"
        );
        assert_eq!(display_name("sftp://nas"), "nas");
    }

    #[test]
    fn recognises_network_entries_in_fstab() {
        for spec in [
            "//nas/media",
            "nas:/export",
            "10.0.0.5:/export/data",
            "[fe80::1]:/x",
        ] {
            assert!(is_network_device(spec), "{spec}");
        }
        for spec in [
            "/dev/sda1",
            "UUID=1234",
            "tmpfs",
            "/dev/disk/by-id/x:/y",
            "LABEL=data",
        ] {
            assert!(!is_network_device(spec), "{spec}");
        }
    }

    const MOUNTINFO: &str = "\
22 28 0:21 / /sys rw,nosuid shared:7 - sysfs sysfs rw
36 1 8:1 / / rw,relatime shared:1 - ext4 /dev/sda1 rw
90 36 0:50 / /mnt/nas rw,relatime shared:60 - nfs4 nas:/export rw,vers=4.2
91 36 0:51 / /mnt/My\\040Music rw,relatime shared:61 - cifs //nas/music rw,vers=3.1.1
92 36 0:52 / /mnt/backup rw,relatime - fuse.sshfs me@host:/ rw
garbage line without a separator
";

    #[test]
    fn finds_network_mounts_in_mountinfo() {
        assert_eq!(
            network_mount_points_in(MOUNTINFO),
            [PathBuf::from("/mnt/nas"), PathBuf::from("/mnt/My Music")]
        );
        assert_eq!(parse_mountinfo(MOUNTINFO).len(), 5);
    }

    #[test]
    fn saved_shares_round_trip_and_survive_junk() {
        let dir = std::env::temp_dir().join(format!("volumes-shares-test-{}", std::process::id()));
        let path = dir.join("sub").join("shares");
        let _ = fs::remove_dir_all(&dir);

        assert!(load_from(&path).is_empty(), "no file yet");

        let shares = vec![
            "smb://nas/media".to_string(),
            "nfs://nas/export".to_string(),
        ];
        save_to(&path, &shares).unwrap();
        assert_eq!(load_from(&path), shares);
        assert!(
            !path.with_extension("tmp").exists(),
            "temp file renamed away"
        );

        fs::write(
            &path,
            "# comment\nsmb://nas/media\n\nnot an address\nsmb://u:pw@nas/secret\nsmb://nas/media\nftp://x/y\n",
        )
        .unwrap();
        assert_eq!(load_from(&path), ["smb://nas/media"]);
        let _ = fs::remove_dir_all(&dir);
    }
}
