use std::{io, path::PathBuf, process::Command};

/// A mountable filesystem on a removable or hot-pluggable drive.
#[derive(Debug, Clone)]
pub struct Device {
    /// Device node, e.g. `/dev/sdb1`.
    pub path: String,
    pub label: Option<String>,
    pub size: String,
    pub mountpoint: Option<PathBuf>,
}

impl Device {
    pub fn is_mounted(&self) -> bool {
        self.mountpoint.is_some()
    }

    /// Label if the filesystem has one, otherwise the device node.
    pub fn name(&self) -> &str {
        self.label.as_deref().unwrap_or(&self.path)
    }
}

/// Partitions on these virtual devices are never listed.
const VIRTUAL_PREFIXES: [&str; 4] = ["/dev/loop", "/dev/ram", "/dev/zram", "/dev/nbd"];

/// Where udisks and users mount data partitions. A fixed-disk partition
/// mounted anywhere else (`/`, `/boot/efi`, `/home`, ...) belongs to the
/// system and is left out.
const USER_MOUNT_DIRS: [&str; 3] = ["/run/media", "/media", "/mnt"];

/// List filesystems on removable drives, plus data partitions of fixed disks,
/// as reported by `lsblk`. Loop, RAM and other virtual devices are left out.
pub fn list() -> io::Result<Vec<Device>> {
    let output = Command::new("lsblk")
        .args([
            "--pairs",
            "--paths",
            "--output",
            "PATH,TYPE,RM,HOTPLUG,FSTYPE,LABEL,SIZE,MOUNTPOINT",
        ])
        .output()?;
    if !output.status.success() {
        return Err(command_error("lsblk", &output.stderr));
    }

    let devices = String::from_utf8_lossy(&output.stdout)
        .lines()
        .filter_map(|line| {
            let pairs = parse_pairs(line);
            let field = |key: &str| {
                pairs
                    .iter()
                    .find(|(k, _)| k == key)
                    .map(|(_, v)| v.clone())
                    .filter(|v| !v.is_empty())
            };
            let path = field("PATH")?;
            let kind = field("TYPE")?;
            let fstype = field("FSTYPE")?;
            let mountpoint = field("MOUNTPOINT").map(PathBuf::from);
            let removable =
                field("RM").as_deref() == Some("1") || field("HOTPLUG").as_deref() == Some("1");
            // Partitions of fixed disks count unless the system itself uses them.
            let data_partition = kind == "part"
                && !VIRTUAL_PREFIXES.iter().any(|p| path.starts_with(p))
                && mountpoint
                    .as_ref()
                    .is_none_or(|m| USER_MOUNT_DIRS.iter().any(|d| m.starts_with(d)));
            let wanted = (removable && matches!(kind.as_str(), "disk" | "part")) || data_partition;
            if !wanted || fstype == "swap" {
                return None;
            }
            Some(Device {
                path,
                label: field("LABEL"),
                size: field("SIZE").unwrap_or_default(),
                mountpoint,
            })
        })
        .collect();
    Ok(devices)
}

/// Mount `device` through udisks, returning its message on success.
pub fn mount(device: &Device) -> io::Result<String> {
    udisksctl("mount", device)
}

/// Unmount `device` through udisks, returning its message on success.
pub fn unmount(device: &Device) -> io::Result<String> {
    udisksctl("unmount", device)
}

fn udisksctl(verb: &str, device: &Device) -> io::Result<String> {
    let output = Command::new("udisksctl")
        .args([
            verb,
            "--no-user-interaction",
            "--block-device",
            &device.path,
        ])
        .output()?;
    if !output.status.success() {
        return Err(command_error("udisksctl", &output.stderr));
    }
    Ok(String::from_utf8_lossy(&output.stdout).trim().to_string())
}

fn command_error(program: &str, stderr: &[u8]) -> io::Error {
    let message = String::from_utf8_lossy(stderr);
    let first = message
        .lines()
        .find(|l| !l.trim().is_empty())
        .unwrap_or("failed");
    io::Error::other(format!("{program}: {}", first.trim()))
}

/// Parse one line of `lsblk --pairs` output: `KEY="value" KEY="value" ...`.
/// Special characters in values are escaped as `\xHH`.
fn parse_pairs(line: &str) -> Vec<(String, String)> {
    let mut pairs = Vec::new();
    let mut rest = line;
    while let Some((key, after)) = rest.split_once("=\"") {
        let Some((value, after)) = after.split_once('"') else {
            break;
        };
        pairs.push((key.trim().to_string(), unescape(value)));
        rest = after;
    }
    pairs
}

fn unescape(value: &str) -> String {
    let mut bytes = Vec::with_capacity(value.len());
    let raw = value.as_bytes();
    let mut i = 0;
    while i < raw.len() {
        if raw[i] == b'\\'
            && raw.get(i + 1) == Some(&b'x')
            && let Some(byte) = value
                .get(i + 2..i + 4)
                .and_then(|hex| u8::from_str_radix(hex, 16).ok())
        {
            bytes.push(byte);
            i += 4;
        } else {
            bytes.push(raw[i]);
            i += 1;
        }
    }
    String::from_utf8_lossy(&bytes).into_owned()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_escaped_pairs() {
        let pairs = parse_pairs(r#"PATH="/dev/sdb1" LABEL="MY\x20USB" MOUNTPOINT="""#);
        assert_eq!(
            pairs,
            vec![
                ("PATH".into(), "/dev/sdb1".into()),
                ("LABEL".into(), "MY USB".into()),
                ("MOUNTPOINT".into(), "".into()),
            ]
        );
    }
}
