//! Finds files by a glob, as bash with `globstar` does.

use std::ffi::OsStr;
use std::fs::{
    self,
    DirEntry,
};
use std::path::{
    Component,
    Path,
    PathBuf,
};

/// The files that `pattern` matches, sorted.
///
/// `*` and `?` match any characters and any character of a name, and the name
/// `**` any number of nested directories. Everything else is literal. Names
/// with a leading dot match only if the pattern has it, too.
pub(crate) fn expand(pattern: &str) -> Vec<PathBuf> {
    // Matches only directories, but `components` drops such an end.
    if let Some("" | ".") = pattern.rsplit(std::path::is_separator).next() {
        return Vec::new();
    }

    let mut paths = vec![PathBuf::new()];
    let mut components = Path::new(pattern).components().peekable();
    while let Some(component) = components.next() {
        let name = component.as_os_str().to_string_lossy();
        if !matches!(component, Component::Normal(_)) || !is_wildcard(&name) {
            for path in &mut paths {
                path.push(component);
            }
            continue;
        }

        if name == "**" {
            let mut nested = Vec::new();
            for path in paths {
                push_directories(path, &mut nested);
            }
            paths = nested;
            // `**/**` finds the same directories several times.
            paths.sort_unstable();
            paths.dedup();
            if components.peek().is_some() {
                continue;
            }
        }
        paths = paths
            .iter()
            .flat_map(|path| {
                entries(path)
                    .map(|it| it.file_name())
                    .filter(|it| matches(&name, it))
                    .map(|it| path.join(it))
            })
            .collect();
    }

    paths.retain(|it| it.is_file());
    paths.sort_unstable();
    return paths;
}

/// Pushes `path` and the directories below it. Does not follow symlinks below
/// `path`, which could lead back to it.
fn push_directories(
    path: PathBuf,
    directories: &mut Vec<PathBuf>,
) {
    for entry in entries(&path) {
        let name = entry.file_name();
        if matches("*", &name) && entry.file_type().is_ok_and(|it| it.is_dir())
        {
            push_directories(path.join(name), directories);
        }
    }
    directories.push(path);
}

/// Nothing if `path` is not a readable directory.
fn entries(path: &Path) -> impl Iterator<Item = DirEntry> + use<> {
    let path = if path.as_os_str().is_empty() {
        Path::new(".")
    }
    else {
        path
    };
    return fs::read_dir(path).into_iter().flatten().flatten();
}

fn is_wildcard(name: &str) -> bool {
    return name.contains(['*', '?']);
}

/// Whether `pattern` matches all of `name`.
fn matches(
    pattern: &str,
    name: &OsStr,
) -> bool {
    let name = name.to_string_lossy();
    if name.starts_with('.') && !pattern.starts_with('.') {
        return false;
    }

    let (mut pattern, mut name) = (pattern.chars(), name.chars());
    // What to match after the last `*`, and the name from where it ends.
    let mut retry = None;
    loop {
        let before = name.clone();
        match (pattern.next(), name.next()) {
            (None, None) => return true,
            (Some('*'), _) => {
                name = before.clone();
                retry = Some((pattern.clone(), before));
                continue;
            }
            (Some('?'), Some(_)) => continue,
            (Some(wanted), Some(it)) if wanted == it => continue,
            _ => {}
        }

        // Let the last `*` match one more character.
        let Some((after, rest)) = &mut retry
        else {
            return false;
        };
        if rest.next().is_none() {
            return false;
        }
        pattern = after.clone();
        name = rest.clone();
    }
}
