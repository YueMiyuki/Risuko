use std::fs;
use std::path::{Path, PathBuf};

use super::util::move_to_free_name;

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
    if can_auto_rename {
        return move_to_free_name(part, dir, name);
    }
    let target = dir.join(name);
    fs::rename(part, &target).map_err(|e| format!("Failed to rename: {e}"))?;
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
        let shown = ["/d/指南.pdf", "/d/指南.pdf.part", "南"].map(without_part_suffix);
        assert_eq!(shown, ["/d/指南.pdf", "/d/指南.pdf", "南"]);
    }
}
