use std::path::{Path, PathBuf};

use super::super::core::metainfo::{is_parts_dir_name, is_safe_component};
use super::CreateError;

const SKIPPED_NAMES: [&str; 3] = [".DS_Store", "Thumbs.db", "desktop.ini"];

#[derive(Debug)]
pub(super) struct SourceFile {
    pub(super) path: PathBuf,
    pub(super) components: Vec<String>,
    pub(super) length: u64,
    pub(super) executable: bool,
}

pub(super) fn collect_files(
    root: &Path,
    exclude: &[PathBuf],
) -> Result<(PathBuf, String, Vec<SourceFile>, bool), CreateError> {
    let io_err = |path: &Path| {
        let path = path.to_path_buf();
        move |source| CreateError::Io { path, source }
    };
    let root = dunce::canonicalize(root).map_err(io_err(root))?;
    let name = root
        .file_name()
        .and_then(|n| n.to_str())
        .filter(|n| is_safe_component(n))
        .ok_or_else(|| CreateError::BadName(root.clone()))?
        .to_string();
    let meta = std::fs::metadata(&root).map_err(io_err(&root))?;
    if meta.is_file() {
        let file = SourceFile {
            executable: is_executable(&meta),
            length: meta.len(),
            components: Vec::new(),
            path: root.clone(),
        };
        return Ok((root, name, vec![file], true));
    }
    let exclude: Vec<PathBuf> = exclude
        .iter()
        .map(|p| dunce::canonicalize(p).unwrap_or_else(|_| p.clone()))
        .collect();
    let mut files = Vec::new();
    walk(&root, &mut Vec::new(), &exclude, &mut files)?;
    if files.is_empty() {
        return Err(CreateError::Empty);
    }
    files.sort_by(|a, b| a.components.cmp(&b.components));
    Ok((root, name, files, false))
}

fn walk(
    dir: &Path,
    prefix: &mut Vec<String>,
    exclude: &[PathBuf],
    out: &mut Vec<SourceFile>,
) -> Result<(), CreateError> {
    let io_err = |source| CreateError::Io {
        path: dir.to_path_buf(),
        source,
    };
    for entry in std::fs::read_dir(dir).map_err(io_err)? {
        let entry = entry.map_err(io_err)?;
        let path = entry.path();
        let file_type = entry.file_type().map_err(io_err)?;
        let name = entry.file_name();
        let name = name.to_str();
        if file_type.is_symlink() || exclude.contains(&path) || name.is_some_and(is_parts_dir_name)
        {
            continue;
        }
        let name = name
            .filter(|n| is_safe_component(n))
            .ok_or_else(|| CreateError::BadName(path.clone()))?
            .to_string();
        if file_type.is_dir() {
            prefix.push(name);
            walk(&path, prefix, exclude, out)?;
            prefix.pop();
        } else if file_type.is_file() && !SKIPPED_NAMES.contains(&name.as_str()) {
            let meta = entry.metadata().map_err(io_err)?;
            let mut components = prefix.clone();
            components.push(name);
            out.push(SourceFile {
                path,
                components,
                length: meta.len(),
                executable: is_executable(&meta),
            });
        }
    }
    Ok(())
}

#[cfg(unix)]
fn is_executable(meta: &std::fs::Metadata) -> bool {
    use std::os::unix::fs::PermissionsExt;
    meta.permissions().mode() & 0o111 != 0
}

#[cfg(not(unix))]
fn is_executable(_meta: &std::fs::Metadata) -> bool {
    false
}
