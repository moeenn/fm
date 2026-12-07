use std::{
    env, fs,
    path::{Component, Path, PathBuf},
};

/// Resolve typed `input` to an absolute path: `~` is the home directory and
/// relative paths start at `cwd`. `.` and `..` are resolved lexically.
pub fn resolve(input: &str, cwd: &Path) -> PathBuf {
    let home = || env::home_dir().unwrap_or_else(|| PathBuf::from("/"));
    let path = if input == "~" {
        home()
    } else if let Some(rest) = input.strip_prefix("~/") {
        home().join(rest)
    } else {
        cwd.join(input)
    };
    let mut normal = PathBuf::new();
    for component in path.components() {
        match component {
            Component::CurDir => {}
            Component::ParentDir => {
                normal.pop();
            }
            other => normal.push(other),
        }
    }
    normal
}

/// Completions of `input`: folders in the folder it names up to its last
/// `/` whose names start (case-insensitively) with the rest. Dotfolders are
/// only offered once the rest starts with `.`.
pub fn suggestions(input: &str, cwd: &Path) -> Vec<String> {
    let (dir, prefix) = match input.rfind('/') {
        Some(i) => input.split_at(i + 1),
        None if input == "~" => return vec!["~/".to_string()],
        None => ("", input),
    };
    let Ok(read) = fs::read_dir(resolve(dir, cwd)) else {
        return Vec::new();
    };
    let prefix = prefix.to_lowercase();
    let mut names: Vec<String> = read
        .filter_map(Result::ok)
        .filter(|de| de.path().is_dir())
        .map(|de| de.file_name().to_string_lossy().into_owned())
        .filter(|name| name.to_lowercase().starts_with(&prefix))
        .filter(|name| !name.starts_with('.') || prefix.starts_with('.'))
        .collect();
    names.sort_by_cached_key(|name| name.to_lowercase());
    names
        .into_iter()
        .map(|name| format!("{dir}{name}/"))
        .collect()
}
