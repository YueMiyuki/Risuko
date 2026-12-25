use std::fs;
use std::path::{Path, PathBuf};

use super::util::reserve_unique_path;

pub(crate) const PART_SUFFIX: &str = ".part";

pub fn without_part_suffix(path: &str) -> &str {
    path.strip_suffix(PART_SUFFIX)
        .filter(|stem| !stem.is_empty() && !stem.ends_with(['/', '\\']))
        .unwrap_or(path)
}

pub(crate) fn part_path(dir: &Path, name: &str) -> PathBuf {
    if name.ends_with(PART_SUFFIX) {
        dir.join(name)
    } else {
        dir.join(format!("{name}{PART_SUFFIX}"))
    }
}

pub(crate) fn finalize(
    part: &Path,
    name: &str,
    dir: &Path,
    can_auto_rename: bool,
) -> Result<PathBuf, String> {
    let name = without_part_suffix(name);
    let target = if can_auto_rename {
        reserve_unique_path(dir, name)?
    } else {
        dir.join(name)
    };
    if let Err(e) = fs::rename(part, &target) {
        if can_auto_rename {
            let _ = fs::remove_file(&target);
        }
        return Err(format!("Failed to rename: {e}"));
    }
    Ok(target)
}

#[cfg(test)]
mod tests {
    use super::without_part_suffix;

    #[test]
    fn only_a_name_loses_the_ending() {
        let shown = ["a.bin.part", "/d/a.part", "/d/.part", ".part", "a.PART"];
        let shown = shown.map(without_part_suffix);
        assert_eq!(shown, ["a.bin", "/d/a", "/d/.part", ".part", "a.PART"]);
    }
}
