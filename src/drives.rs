//! The drives of the location list (HDIR-306): which mounts a user cares
//! about, and how to ask about one. The filtering is pure; reading the mount
//! table and asking a drive for its space block, so they run on workers only.

use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};
use std::sync::Arc;

use crate::permdel::unescape_mount_field;

/// One drive row.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Drive {
    /// Empty when not known yet (a Windows volume name is asked per drive).
    pub name: String,
    pub root: PathBuf,
}

/// One entry of the macOS mount list.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MacMount {
    pub point: PathBuf,
    pub fstype: String,
    /// `MNT_DONTBROWSE`: the Finder does not show it either.
    pub hidden: bool,
}

/// Filesystems that hold no files of the user.
const PSEUDO: [&str; 26] = [
    "proc",
    "sysfs",
    "tmpfs",
    "ramfs",
    "devtmpfs",
    "devpts",
    "cgroup",
    "cgroup2",
    "squashfs",
    "overlay",
    "autofs",
    "bpf",
    "tracefs",
    "debugfs",
    "securityfs",
    "efivarfs",
    "pstore",
    "mqueue",
    "hugetlbfs",
    "configfs",
    "fusectl",
    "binfmt_misc",
    "nsfs",
    "rpc_pipefs",
    "fuse.portal",
    "fuse.gvfsd-fuse",
];

/// Network filesystems: listed wherever they are mounted.
const NETWORK: [&str; 20] = [
    "nfs",
    "nfs4",
    "cifs",
    "smb3",
    "smbfs",
    "sshfs",
    "fuse.sshfs",
    "fuse.rclone",
    "ceph",
    "fuse.ceph",
    "glusterfs",
    "fuse.glusterfs",
    "davfs",
    "vboxsf",
    "fuse.vmhgfs-fuse",
    "fuse.s3fs",
    "fuse.gcsfuse",
    "fuse.juicefs",
    "lustre",
    "afs",
];

fn path_of(bytes: Vec<u8>) -> PathBuf {
    #[cfg(unix)]
    {
        use std::os::unix::ffi::OsStringExt;
        PathBuf::from(std::ffi::OsString::from_vec(bytes))
    }
    #[cfg(not(unix))]
    {
        PathBuf::from(String::from_utf8_lossy(&bytes).into_owned())
    }
}

fn drive_at(root: PathBuf) -> Drive {
    let name = match root.file_name() {
        Some(n) => n.to_string_lossy().into_owned(),
        None => crate::i18n::t("루트", "Root").to_string(),
    };
    Drive { name, root }
}

/// Filesystems of real disks whose source is not a device.
const DISKS: [&str; 4] = ["zfs", "btrfs", "9p", "virtiofs"];

/// Folders of the system (and what is under them), never a drive. Container
/// and kubelet volumes are under `/var`.
const SYSTEM: [&str; 12] = [
    "/boot", "/efi", "/etc", "/usr", "/var", "/opt", "/tmp", "/snap", "/run", "/proc", "/sys",
    "/dev",
];

fn under(point: &[u8], top: &str) -> bool {
    let rest = point.strip_prefix(top.as_bytes());
    rest.is_some_and(|r| r.is_empty() || r.first() == Some(&b'/'))
}

/// The drives in the text of Linux's `/proc/self/mountinfo`: `/`, what is
/// mounted under `/media`, `/run/media` and `/mnt`, and real disks and
/// network filesystems anywhere but in the system's folders.
pub fn linux_drives(text: &[u8]) -> Vec<Drive> {
    linux_drives_of(&linux_mounts(text))
}

/// Of those the ones that are disks of this computer. To look at them asks no
/// server and mounts nothing, also not on the way there.
#[cfg(any(target_os = "linux", test))]
pub(crate) fn linux_local_disks(text: &[u8]) -> Vec<PathBuf> {
    let mounts = linux_mounts(text);
    let bytes = |p: &Path| p.as_os_str().as_encoded_bytes().to_vec();
    let far = |m: &Mount| {
        let fstype = m.fstype.as_str();
        let asks = ["9p", "autofs"].contains(&fstype) || NETWORK.contains(&fstype);
        asks || fstype.starts_with("fuse.")
    };
    let far: Vec<String> = (mounts.iter().filter(|(_, m)| far(m)))
        .map(|(point, _)| String::from_utf8_lossy(point).into_owned())
        .collect();
    let near = |d: &Drive| {
        let point = bytes(&d.root);
        !far.iter().any(|top| under(&point, top))
    };
    let drives = linux_drives_of(&mounts).into_iter();
    drives.filter(near).map(|d| d.root).collect()
}

struct Mount {
    fstype: String,
    device: bool,
    /// The device and the folder of it that is mounted.
    what: Vec<u8>,
}

/// One entry per mount point, the last: it covers the ones before it.
fn linux_mounts(text: &[u8]) -> BTreeMap<Vec<u8>, Mount> {
    let mut mounts = BTreeMap::new();
    for line in text.split(|&b| b == b'\n') {
        let fields: Vec<&[u8]> = line.split(|&b| b == b' ').collect();
        // the optional fields end with a lone `-`
        let Some(dash) = fields.iter().skip(6).position(|f| *f == b"-") else {
            continue;
        };
        let (Some(point), Some(fstype), Some(source)) =
            (fields.get(4), fields.get(dash + 7), fields.get(dash + 8))
        else {
            continue;
        };
        let Ok(point) = unescape_mount_field(point) else {
            continue;
        };
        if point.first() == Some(&b'/') {
            let mount = Mount {
                fstype: String::from_utf8_lossy(fstype).into_owned(),
                device: source.starts_with(b"/dev/"),
                what: [fields[2], fields[3]].join(&b' '),
            };
            mounts.insert(point, mount);
        }
    }
    mounts
}

fn linux_drives_of(mounts: &BTreeMap<Vec<u8>, Mount>) -> Vec<Drive> {
    let listed = mounts.iter().filter(|(point, m)| {
        let (point, fstype) = (point.as_slice(), m.fstype.as_str());
        if point == b"/" {
            return true;
        }
        if PSEUDO.contains(&fstype) {
            return false;
        }
        let within = |tops: &[&str]| tops.iter().any(|top| under(point, top));
        // (ostree systems keep /mnt and /media under /var)
        if within(&["/media", "/run/media", "/mnt", "/var/mnt", "/var/media"]) {
            return true;
        }
        (within(&["/var/home", "/var/srv", "/var/opt"]) || !within(&SYSTEM))
            && (m.device || DISKS.contains(&fstype) || NETWORK.contains(&fstype))
    });
    // one row for a folder mounted twice (a bind mount): `/`, else the
    // shortest path (`/` is the shortest there is)
    let mut shown: BTreeMap<&[u8], &Vec<u8>> = BTreeMap::new();
    for (point, m) in listed {
        let kept = shown.entry(&m.what).or_insert(point);
        if (point.len(), point) < (kept.len(), *kept) {
            *kept = point;
        }
    }
    let mut points: Vec<Vec<u8>> = shown.into_values().cloned().collect();
    points.sort();
    points.into_iter().map(|p| drive_at(path_of(p))).collect()
}

/// Network and FUSE filesystems of macOS: listed wherever they are mounted.
const MAC_NETWORK: [&str; 6] = ["nfs", "smbfs", "afpfs", "webdav", "macfuse", "osxfuse"];

/// The drives in the macOS mount list: `/`, what is under `/Volumes`, and
/// network and FUSE mounts outside the system's folders.
pub fn mac_drives(mounts: &[MacMount]) -> Vec<Drive> {
    let shown = |m: &MacMount| {
        if m.point == Path::new("/") {
            return true;
        }
        if m.hidden {
            return false;
        }
        if let Ok(below) = m.point.strip_prefix("/Volumes") {
            return below
                .iter()
                .next()
                .is_some_and(|first| !first.to_string_lossy().starts_with('.'));
        }
        MAC_NETWORK.contains(&m.fstype.as_str())
            && !["/System", "/private", "/dev"]
                .into_iter()
                .any(|top| m.point.starts_with(top))
    };
    let roots: BTreeSet<&PathBuf> = mounts
        .iter()
        .filter(|m| shown(m))
        .map(|m| &m.point)
        .collect();
    roots.into_iter().map(|r| drive_at(r.clone())).collect()
}

/// The drives of this computer now; `None` when the system does not tell.
/// No drive is asked anything, but call it on a worker all the same.
#[cfg(target_os = "linux")]
fn system_drives() -> Option<Vec<Drive>> {
    let text = std::fs::read("/proc/self/mountinfo").ok()?;
    Some(linux_drives(&text))
}

#[cfg(target_os = "macos")]
fn system_drives() -> Option<Vec<Drive>> {
    use std::os::unix::ffi::OsStrExt;
    // SAFETY: a null buffer asks for the count only.
    let count = unsafe { libc::getfsstat(std::ptr::null_mut(), 0, libc::MNT_NOWAIT) };
    // (room for what is mounted between the two calls)
    let room = usize::try_from(count).ok()? + 8;
    // SAFETY: `statfs` is plain data.
    let mut buf: Vec<libc::statfs> = vec![unsafe { std::mem::zeroed() }; room];
    let bytes = libc::c_int::try_from(std::mem::size_of_val(buf.as_slice())).ok()?;
    // SAFETY: the buffer is `bytes` long. `MNT_NOWAIT` returns what the
    // kernel has, so a dead share does not hold the call.
    let got = unsafe { libc::getfsstat(buf.as_mut_ptr(), bytes, libc::MNT_NOWAIT) };
    buf.truncate(usize::try_from(got).ok()?);
    let field = |f: &[libc::c_char]| -> Vec<u8> {
        f.iter()
            .take_while(|&&c| c != 0)
            .map(|&c| c as u8)
            .collect()
    };
    let mounts: Vec<MacMount> = buf
        .iter()
        .map(|m| MacMount {
            point: std::ffi::OsStr::from_bytes(&field(&m.f_mntonname)).into(),
            fstype: String::from_utf8_lossy(&field(&m.f_fstypename)).into_owned(),
            hidden: m.f_flags & libc::MNT_DONTBROWSE as u32 != 0,
        })
        .collect();
    Some(mac_drives(&mounts))
}

#[cfg(windows)]
fn system_drives() -> Option<Vec<Drive>> {
    Some(at_start())
}

#[cfg(not(any(target_os = "linux", target_os = "macos", windows)))]
fn system_drives() -> Option<Vec<Drive>> {
    None
}

/// The label of the volume at `root`. Blocking.
#[cfg(windows)]
fn volume_name(root: &Path) -> Option<String> {
    use std::os::windows::ffi::OsStrExt;
    use windows_sys::Win32::Storage::FileSystem::GetVolumeInformationW;
    let wide: Vec<u16> = root.as_os_str().encode_wide().chain([0]).collect();
    let mut name = [0u16; 261];
    // SAFETY: a NUL-terminated root, a buffer with its length, and null for
    // what is not asked for.
    let ok = crate::platform::without_disk_dialog(|| unsafe {
        GetVolumeInformationW(
            wide.as_ptr(),
            name.as_mut_ptr(),
            name.len() as u32,
            std::ptr::null_mut(),
            std::ptr::null_mut(),
            std::ptr::null_mut(),
            std::ptr::null_mut(),
            0,
        )
    });
    let len = name.iter().position(|&c| c == 0)?;
    (ok != 0 && len > 0).then(|| String::from_utf16_lossy(&name[..len]))
}

/// Volume names are only asked for on Windows; elsewhere the folder names them.
#[cfg(not(windows))]
fn volume_name(_: &Path) -> Option<String> {
    None
}

/// What asking one drive told.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Info {
    /// `(available, total)` bytes.
    pub space: Option<(u64, u64)>,
    pub name: Option<String>,
}

/// The drives known before the first read, without asking any of them: the
/// Windows drive letters.
pub fn at_start() -> Vec<Drive> {
    crate::platform::drive_roots()
        .into_iter()
        .map(|root| Drive {
            name: String::new(),
            root,
        })
        .collect()
}

/// Where the drives come from; a test replaces it. Both calls run on workers.
#[derive(Clone)]
pub struct Source {
    /// `None`: not known, the drives shown stay.
    pub list: Arc<dyn Fn() -> Option<Vec<Drive>> + Send + Sync>,
    /// May never return (a dead network drive).
    pub info: Arc<dyn Fn(&Path) -> Info + Send + Sync>,
}

impl Source {
    /// Nothing is read: the default, so that tests see no real mounts.
    pub fn none() -> Source {
        Source {
            list: Arc::new(|| None),
            info: Arc::new(|_| Info::default()),
        }
    }

    pub fn system() -> Source {
        Source {
            list: Arc::new(system_drives),
            info: Arc::new(|root| Info {
                space: crate::platform::disk_space(root),
                name: volume_name(root),
            }),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn paths(d: &[Drive]) -> Vec<String> {
        d.iter().map(|d| d.root.display().to_string()).collect()
    }

    const TABLE: &str = r#"22 1 8:2 / / rw,relatime shared:1 - ext4 /dev/sda2 rw
23 22 0:22 / /proc rw - proc proc rw
24 22 0:23 / /sys rw - sysfs sysfs rw
25 22 0:5 / /dev rw - devtmpfs udev rw
26 25 0:24 / /dev/shm rw - tmpfs tmpfs rw
27 24 0:25 / /sys/fs/cgroup rw - cgroup2 cgroup2 rw
28 24 0:26 / /sys/fs/bpf rw - bpf bpf rw
29 24 0:27 / /sys/kernel/tracing rw - tracefs tracefs rw
30 24 0:28 / /sys/firmware/efi/efivars rw - efivarfs efivarfs rw
31 22 8:1 / /boot rw - ext4 /dev/sda1 rw
32 31 8:3 / /boot/efi rw - vfat /dev/sda3 rw
33 22 7:0 / /snap/core/1 ro - squashfs /dev/loop0 ro
34 22 0:40 / /var/lib/docker/overlay2/x/merged rw - overlay overlay rw
35 22 0:41 / /net rw - autofs systemd-1 rw
36 22 8:17 / /media/me/USB\040STICK rw shared:2 master:1 - vfat /dev/sdb1 rw
37 22 8:33 / /run/media/me/한글\040'디스크' rw - exfat /dev/sdc1 rw
38 22 8:49 / /mnt/data rw - ext4 /dev/sdd1 rw
39 22 0:50 / /home/me/share rw - fuse.sshfs me@host:/x rw
40 22 0:51 / /srv/nfs rw - nfs4 server:/export rw
41 22 0:52 / /srv/win rw - cifs //server/share rw
42 22 8:65 / /home/me/stick rw - vfat /dev/sde1 rw
43 22 8:81 / /var/fixed rw - ext4 /dev/sdf1 rw
44 22 0:53 / /mnt/wsl rw - tmpfs none rw
45 22 0:54 / /run/user/1000/gvfs rw - fuse.gvfsd-fuse gvfsd-fuse rw
46 22 0:55 / /mnt/auto rw - autofs systemd-1 rw
47 22 259:3 / /home rw - ext4 /dev/nvme0n1p3 rw
48 22 0:60 / /tank rw - zfs tank rw
49 22 0:61 /@data /data rw - btrfs /dev/sdg1 rw,subvol=/@data
50 22 0:62 / /var/lib/kubelet/pods/p/volumes/nfs rw - nfs4 server:/k rw
51 22 0:63 / /vm/host rw - 9p hostshare rw
52 22 0:64 / /vm/shared rw - virtiofs myfs rw
53 22 259:3 / /home rw - ext4 /dev/nvme0n1p3 rw
"#;

    #[test]
    fn linux_keeps_the_mounts_a_user_cares_about() {
        let got = linux_drives(TABLE.as_bytes());
        assert_eq!(
            paths(&got),
            [
                "/",
                "/data",
                "/home",
                "/home/me/share",
                "/home/me/stick",
                "/media/me/USB STICK",
                "/mnt/data",
                "/run/media/me/한글 '디스크'",
                "/srv/nfs",
                "/srv/win",
                "/tank",
                "/vm/host",
                "/vm/shared",
            ]
        );
        assert_eq!(got[5].name, "USB STICK");
        assert_eq!(got[7].name, "한글 '디스크'");
    }

    /// Nothing that asks a server or mounts something as it is looked at.
    #[test]
    fn the_local_disks_are_the_drives_without_the_network() {
        let got = linux_local_disks(TABLE.as_bytes());
        for off in [
            "/home/me/share",
            "/srv/nfs",
            "/srv/win",
            "/vm/host",
            "/mnt/auto",
        ] {
            assert!(!got.contains(&PathBuf::from(off)), "{off}");
        }
        for on in [
            "/",
            "/data",
            "/home",
            "/mnt/data",
            "/tank",
            "/run/media/me/한글 '디스크'",
        ] {
            assert!(got.contains(&PathBuf::from(on)), "{on}");
        }
        // a disk below a share or an automount: the way to it leads there
        let t = "1 0 8:1 / / rw - ext4 /dev/sda1 rw\n\
                 2 1 0:2 / /srv/n rw - nfs4 h:/n rw\n\
                 3 2 8:2 / /srv/n/disk rw - ext4 /dev/sdb1 rw\n\
                 4 1 0:3 / /auto rw - autofs a rw\n\
                 5 4 8:3 / /auto/x rw - ext4 /dev/sdc1 rw\n\
                 6 1 0:4 / /home/me/f rw - fuse.odd odd rw\n\
                 7 1 0:5 / /mnt/odd rw - fuse.odd odd rw\n\
                 8 1 8:4 / /mnt/ntfs rw - fuseblk /dev/sdd1 rw\n";
        let got = linux_local_disks(t.as_bytes());
        assert_eq!(got, ["/", "/mnt/ntfs"].map(PathBuf::from));
    }

    #[test]
    fn system_paths_are_never_drives() {
        let points = [
            "/boot",
            "/boot/efi",
            "/efi",
            "/usr",
            "/usr/lib/wsl/drivers",
            "/var",
            "/var/log",
            "/var/lib/kubelet/pods/x/volumes/v",
            "/var/lib/docker/volumes/v",
            "/opt",
            "/tmp",
            "/snap/x",
            "/run/user/1000",
            "/etc/hosts",
            "/proc/x",
            "/sys/x",
            "/dev/x",
        ];
        for point in points {
            for (fstype, source) in [("ext4", "/dev/sda9"), ("nfs4", "h:/x")] {
                let line = format!("9 1 8:9 / {point} rw - {fstype} {source} rw\n");
                assert!(linux_drives(line.as_bytes()).is_empty(), "{point} {fstype}");
            }
        }
    }

    #[test]
    fn the_root_of_a_container_is_listed_and_the_last_mount_on_a_point_counts() {
        let t = "1 0 0:1 / / rw - overlay overlay rw\n\
                 2 1 0:2 / /mnt/a rw - autofs systemd-1 rw\n\
                 3 2 0:3 / /mnt/a rw - nfs h:/a rw\n\
                 4 1 8:1 / /mnt/b rw - ext4 /dev/sda1 rw\n\
                 5 4 0:4 / /mnt/b rw - tmpfs tmpfs rw\n\
                 broken line\n";
        assert_eq!(paths(&linux_drives(t.as_bytes())), ["/", "/mnt/a"]);
    }

    fn mac(point: &str, fstype: &str, hidden: bool) -> MacMount {
        MacMount {
            point: point.into(),
            fstype: fstype.into(),
            hidden,
        }
    }

    #[test]
    fn mac_keeps_the_root_and_the_volumes() {
        let got = mac_drives(&[
            mac("/Volumes/My Disk '한글'", "hfs", false),
            mac("/", "apfs", false),
            mac("/dev", "devfs", true),
            mac("/System/Volumes/Data", "apfs", true),
            mac("/Volumes/.timemachine/x", "apfs", false),
            mac("/Volumes/Recovery", "apfs", true),
            mac("/Volumes/share", "smbfs", false),
            mac("/Users/me/mnt", "nfs", false),
        ]);
        assert_eq!(
            paths(&got),
            [
                "/",
                "/Users/me/mnt",
                "/Volumes/My Disk '한글'",
                "/Volumes/share"
            ]
        );
        assert_eq!(got[2].name, "My Disk '한글'");
    }

    #[test]
    fn mac_lists_network_and_fuse_mounts_wherever_they_are() {
        let types = ["nfs", "smbfs", "afpfs", "webdav", "macfuse", "osxfuse"];
        let mut mounts: Vec<MacMount> = types
            .iter()
            .map(|t| mac(&format!("/Users/me/{t}"), t, false))
            .collect();
        for system in ["/System/x", "/private/x", "/dev/x"] {
            mounts.push(mac(system, "nfs", false));
        }
        mounts.push(mac("/Users/me/disk", "apfs", false));
        mounts.push(mac("/Users/me/hidden", "nfs", true));
        let mut want: Vec<String> = types.iter().map(|t| format!("/Users/me/{t}")).collect();
        want.sort();
        assert_eq!(paths(&mac_drives(&mounts)), want);
    }

    #[test]
    fn ostree_keeps_the_users_folders_under_var() {
        let t = "1 0 0:1 / / rw - overlay overlay rw\n\
                 2 1 8:1 /a /var/home rw - btrfs /dev/sda3 rw\n\
                 3 1 8:2 / /var/mnt/disk rw - ext4 /dev/sdb1 rw\n\
                 4 1 0:7 / /var/mnt/fuse rw - fuse.something x rw\n\
                 5 1 8:3 / /var/media/stick rw - vfat /dev/sdc1 rw\n\
                 6 1 0:8 / /var/srv/share rw - nfs4 h:/x rw\n\
                 7 1 8:4 / /var/opt rw - ext4 /dev/sdd1 rw\n\
                 8 1 8:5 / /var/log rw - ext4 /dev/sde1 rw\n\
                 9 1 0:9 / /var/homeless rw - nfs4 h:/y rw\n";
        assert_eq!(
            paths(&linux_drives(t.as_bytes())),
            [
                "/",
                "/var/home",
                "/var/media/stick",
                "/var/mnt/disk",
                "/var/mnt/fuse",
                "/var/opt",
                "/var/srv/share",
            ]
        );
    }

    #[test]
    fn a_folder_bound_twice_is_one_drive() {
        let t = "1 0 8:1 / / rw - ext4 /dev/sda1 rw\n\
                 2 1 8:1 / /home/me/again-root rw - ext4 /dev/sda1 rw\n\
                 3 1 8:2 / /srv/a-long-name rw - ext4 /dev/sdb1 rw\n\
                 4 1 8:2 / /data rw - ext4 /dev/sdb1 rw\n\
                 5 1 0:30 /@ /pool rw - btrfs /dev/sdc1 rw\n\
                 6 1 0:30 /@home /home rw - btrfs /dev/sdc1 rw\n\
                 7 1 8:2 /sub /srv/part rw - ext4 /dev/sdb1 rw\n";
        assert_eq!(
            paths(&linux_drives(t.as_bytes())),
            ["/", "/data", "/home", "/pool", "/srv/part"]
        );
    }

    #[test]
    fn network_filesystems_are_drives_outside_the_usual_folders() {
        for fstype in [
            "vboxsf",
            "fuse.vmhgfs-fuse",
            "fuse.s3fs",
            "fuse.gcsfuse",
            "fuse.juicefs",
            "lustre",
            "afs",
        ] {
            let line = format!("9 1 0:9 / /srv/x\\040'공유' rw - {fstype} src rw\n");
            assert_eq!(
                paths(&linux_drives(line.as_bytes())),
                ["/srv/x '공유'"],
                "{fstype}"
            );
        }
    }

    #[test]
    fn a_gvfs_bridge_is_never_a_drive() {
        // it holds every gvfs share at once: a space of it would mean nothing
        for point in ["/run/user/1000/gvfs", "/home/me/.gvfs", "/mnt/gvfs"] {
            let line = format!("9 1 0:9 / {point} rw - fuse.gvfsd-fuse gvfsd-fuse rw\n");
            assert!(linux_drives(line.as_bytes()).is_empty(), "{point}");
        }
    }
}
