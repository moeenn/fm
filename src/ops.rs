use std::{
    fs, io,
    os::unix,
    path::{Path, PathBuf},
};

/// Copy `src` to `dst`, recursing into folders and recreating symlinks as links.
pub fn copy(src: &Path, dst: &Path) -> io::Result<()> {
    let meta = fs::symlink_metadata(src)?;
    if meta.file_type().is_symlink() {
        unix::fs::symlink(fs::read_link(src)?, dst)
    } else if meta.is_dir() {
        fs::create_dir(dst)?;
        for entry in fs::read_dir(src)? {
            let entry = entry?;
            copy(&entry.path(), &dst.join(entry.file_name()))?;
        }
        Ok(())
    } else {
        fs::copy(src, dst).map(|_| ())
    }
}

/// Move `src` to `dst`, falling back to copy-and-delete across filesystems.
pub fn rename(src: &Path, dst: &Path) -> io::Result<()> {
    match fs::rename(src, dst) {
        Err(err) if err.kind() == io::ErrorKind::CrossesDevices => {
            copy(src, dst)?;
            remove(src)
        }
        result => result,
    }
}

/// Delete `path`; folders are removed with their contents, links are not followed.
pub fn remove(path: &Path) -> io::Result<()> {
    if fs::symlink_metadata(path)?.is_dir() {
        fs::remove_dir_all(path)
    } else {
        fs::remove_file(path)
    }
}

/// Paste `src` into `dir` under its own name, moving it when `cut` is set.
/// Returns the destination path.
pub fn paste(src: &Path, dir: &Path, cut: bool) -> io::Result<PathBuf> {
    let name = src
        .file_name()
        .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidInput, "no file name"))?;
    if dir.starts_with(src) {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "cannot paste a folder into itself",
        ));
    }
    let dst = dir.join(name);
    if fs::symlink_metadata(&dst).is_ok() {
        return Err(io::Error::new(
            io::ErrorKind::AlreadyExists,
            "already exists",
        ));
    }
    if cut {
        rename(src, &dst)
    } else {
        copy(src, &dst)
    }?;
    Ok(dst)
}

/// Default name for a duplicate of `name`: `<stem>_copy.<ext>` for files,
/// `<name>_copy` for folders and files without an extension.
pub fn duplicate_name(name: &str, is_dir: bool) -> String {
    let path = Path::new(name);
    match (is_dir, path.file_stem(), path.extension()) {
        (false, Some(stem), Some(ext)) => {
            format!("{}_copy.{}", stem.to_string_lossy(), ext.to_string_lossy())
        }
        _ => format!("{name}_copy"),
    }
}

#[cfg(test)]
mod tests {
    use super::duplicate_name;

    #[test]
    fn duplicate_names() {
        assert_eq!(duplicate_name("notes.txt", false), "notes_copy.txt");
        assert_eq!(duplicate_name("a.tar.gz", false), "a.tar_copy.gz");
        assert_eq!(duplicate_name("Makefile", false), "Makefile_copy");
        assert_eq!(duplicate_name(".bashrc", false), ".bashrc_copy");
        assert_eq!(duplicate_name("conf.d", true), "conf.d_copy");
    }
}
