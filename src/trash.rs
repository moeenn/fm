//! The home trash of the freedesktop.org trash spec: `$XDG_DATA_HOME/Trash`,
//! holding trashed entries in `files/` and their original locations in `info/`.

use std::{
    env, fs,
    io::{self, Write},
    os::unix::ffi::{OsStrExt, OsStringExt},
    path::{Path, PathBuf},
    time::{SystemTime, UNIX_EPOCH},
};

use crate::ops;

#[derive(Debug, Clone)]
pub struct TrashItem {
    /// Name under `files/` and, with `.trashinfo`, under `info/`.
    pub id: String,
    /// Where the entry was trashed from.
    pub original: PathBuf,
    /// Time of trashing as `YYYY-MM-DDThh:mm:ss`.
    deleted_at: String,
    /// Whether the trashed entry is a folder (links to folders are not).
    pub is_dir: bool,
}

impl TrashItem {
    fn file(&self) -> io::Result<PathBuf> {
        Ok(dir()?.join("files").join(&self.id))
    }

    fn info(&self) -> io::Result<PathBuf> {
        Ok(dir()?.join("info").join(format!("{}.trashinfo", self.id)))
    }

    /// Original name, with a trailing `/` for folders.
    pub fn display_name(&self) -> String {
        let name = self
            .original
            .file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_else(|| self.id.clone());
        if self.is_dir {
            format!("{name}/")
        } else {
            name
        }
    }
}

fn dir() -> io::Result<PathBuf> {
    let data = env::var_os("XDG_DATA_HOME")
        .map(PathBuf::from)
        .filter(|p| p.is_absolute())
        .or_else(|| env::home_dir().map(|h| h.join(".local/share")))
        .ok_or_else(|| io::Error::new(io::ErrorKind::NotFound, "no home folder"))?;
    Ok(data.join("Trash"))
}

/// Move `path` into the trash, recording where it came from.
pub fn trash(path: &Path) -> io::Result<()> {
    let path = std::path::absolute(path)?;
    let name = path
        .file_name()
        .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidInput, "no file name"))?
        .to_string_lossy()
        .into_owned();
    let trash = dir()?;
    let files = trash.join("files");
    let info = trash.join("info");
    fs::create_dir_all(&files)?;
    fs::create_dir_all(&info)?;

    // Claim a free id by creating its info file exclusively.
    let mut n = 1;
    let (id, info_path, mut info_file) = loop {
        let id = if n == 1 {
            name.clone()
        } else {
            format!("{name}.{n}")
        };
        n += 1;
        if fs::symlink_metadata(files.join(&id)).is_ok() {
            continue;
        }
        let info_path = info.join(format!("{id}.trashinfo"));
        match fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&info_path)
        {
            Ok(file) => break (id, info_path, file),
            Err(err) if err.kind() == io::ErrorKind::AlreadyExists => continue,
            Err(err) => return Err(err),
        }
    };

    let result = write!(
        info_file,
        "[Trash Info]\nPath={}\nDeletionDate={}\n",
        encode(&path),
        now()
    )
    .and_then(|()| ops::rename(&path, &files.join(&id)));
    if result.is_err() {
        let _ = fs::remove_file(info_path);
    }
    result
}

/// Everything in the trash, folders first, then most recently trashed first.
pub fn list() -> io::Result<Vec<TrashItem>> {
    let trash = dir()?;
    let (info, files) = (trash.join("info"), trash.join("files"));
    let entries = match fs::read_dir(&info) {
        Ok(entries) => entries,
        Err(err) if err.kind() == io::ErrorKind::NotFound => return Ok(Vec::new()),
        Err(err) => return Err(err),
    };
    let mut items: Vec<TrashItem> = entries
        .filter_map(Result::ok)
        .filter_map(|e| {
            let id = e
                .file_name()
                .to_str()?
                .strip_suffix(".trashinfo")?
                .to_string();
            let text = fs::read_to_string(e.path()).ok()?;
            let mut original = None;
            let mut deleted_at = String::new();
            for line in text.lines() {
                if let Some(value) = line.strip_prefix("Path=") {
                    original = Some(PathBuf::from(std::ffi::OsString::from_vec(decode(value))));
                } else if let Some(value) = line.strip_prefix("DeletionDate=") {
                    deleted_at = value.to_string();
                }
            }
            Some(TrashItem {
                original: original?,
                deleted_at,
                is_dir: fs::symlink_metadata(files.join(&id)).is_ok_and(|m| m.is_dir()),
                id,
            })
        })
        .collect();
    items.sort_by(|a, b| b.deleted_at.cmp(&a.deleted_at).then(a.id.cmp(&b.id)));
    items.sort_by_key(|item| !item.is_dir);
    Ok(items)
}

/// Move `item` back to where it was trashed from.
pub fn restore(item: &TrashItem) -> io::Result<()> {
    if fs::symlink_metadata(&item.original).is_ok() {
        return Err(io::Error::new(
            io::ErrorKind::AlreadyExists,
            format!("{} already exists", item.original.display()),
        ));
    }
    if let Some(parent) = item.original.parent() {
        fs::create_dir_all(parent)?;
    }
    ops::rename(&item.file()?, &item.original)?;
    fs::remove_file(item.info()?)
}

/// Delete `item` for good.
pub fn purge(item: &TrashItem) -> io::Result<()> {
    match ops::remove(&item.file()?) {
        Err(err) if err.kind() != io::ErrorKind::NotFound => return Err(err),
        _ => {}
    }
    fs::remove_file(item.info()?)
}

/// Delete everything in the trash for good, including entries whose info
/// file is missing or unreadable.
pub fn empty() -> io::Result<()> {
    let trash = dir()?;
    // Files go first so a failure leaves their info, and so the listing, intact.
    for sub in ["files", "info"] {
        let entries = match fs::read_dir(trash.join(sub)) {
            Ok(entries) => entries,
            Err(err) if err.kind() == io::ErrorKind::NotFound => continue,
            Err(err) => return Err(err),
        };
        for entry in entries {
            ops::remove(&entry?.path())?;
        }
    }
    Ok(())
}

/// Percent-encode a path for the `Path=` key, keeping `/` and unreserved bytes.
fn encode(path: &Path) -> String {
    path.as_os_str()
        .as_bytes()
        .iter()
        .map(|&b| match b {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'.' | b'_' | b'~' | b'/' => {
                (b as char).to_string()
            }
            _ => format!("%{b:02X}"),
        })
        .collect()
}

fn decode(s: &str) -> Vec<u8> {
    let bytes = s.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%'
            && let Some(b) = s
                .get(i + 1..i + 3)
                .and_then(|h| u8::from_str_radix(h, 16).ok())
        {
            out.push(b);
            i += 3;
        } else {
            out.push(bytes[i]);
            i += 1;
        }
    }
    out
}

/// The current time as `YYYY-MM-DDThh:mm:ss` (UTC).
fn now() -> String {
    let secs = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0);
    let (days, rem) = (secs.div_euclid(86400), secs.rem_euclid(86400));
    // Civil date from days since 1970-01-01 (Howard Hinnant's algorithm).
    let z = days + 719468;
    let era = z.div_euclid(146097);
    let doe = z.rem_euclid(146097);
    let yoe = (doe - doe / 1460 + doe / 36524 - doe / 146096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let day = doy - (153 * mp + 2) / 5 + 1;
    let month = if mp < 10 { mp + 3 } else { mp - 9 };
    let year = yoe + era * 400 + if month <= 2 { 1 } else { 0 };
    format!(
        "{year:04}-{month:02}-{day:02}T{:02}:{:02}:{:02}",
        rem / 3600,
        rem % 3600 / 60,
        rem % 60
    )
}

#[cfg(test)]
mod tests {
    use std::path::Path;

    use super::{decode, encode};

    #[test]
    fn path_encoding() {
        let path = Path::new("/home/me/my notes%.txt");
        assert_eq!(encode(path), "/home/me/my%20notes%25.txt");
        assert_eq!(decode(&encode(path)), path.as_os_str().as_encoded_bytes());
    }
}
