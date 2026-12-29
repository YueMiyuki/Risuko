#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FileRole {
    Data,
    Par2Index,
    Par2Volume { blocks: Option<u32> },
}

pub fn file_role(name: &str) -> FileRole {
    let lower = name.to_ascii_lowercase();
    let Some(stem) = lower.strip_suffix(".par2") else {
        return FileRole::Data;
    };
    let Some((_, range)) = stem.rsplit_once(".vol") else {
        return FileRole::Par2Index;
    };
    if !range.starts_with(|c: char| c.is_ascii_digit()) {
        return FileRole::Par2Index;
    }
    let is_number = |part: &str| !part.is_empty() && part.bytes().all(|b| b.is_ascii_digit());
    let blocks = range
        .split_once(['+', '-'])
        .filter(|(first, count)| is_number(first) && is_number(count))
        .and_then(|(_, count)| count.parse().ok());
    FileRole::Par2Volume { blocks }
}

fn volume_blocks(name: &str) -> Option<u32> {
    match file_role(name) {
        FileRole::Par2Volume { blocks } => blocks,
        FileRole::Data | FileRole::Par2Index => None,
    }
}

// The volumes that wait until a repair asks for them
pub fn deferred_par2_volumes<S: AsRef<str>>(names: &[S]) -> Vec<usize> {
    let roles: Vec<FileRole> = names.iter().map(|name| file_role(name.as_ref())).collect();
    let mut deferred: Vec<usize> = (0..names.len())
        .filter(|&index| matches!(roles[index], FileRole::Par2Volume { .. }))
        .collect();
    // Without an index file the smallest volume has to stand in for it
    if !roles.contains(&FileRole::Par2Index) {
        let smallest = (0..deferred.len()).min_by_key(|&position| {
            let index = deferred[position];
            (
                volume_blocks(names[index].as_ref()).unwrap_or(u32::MAX),
                index,
            )
        });
        if let Some(position) = smallest {
            deferred.remove(position);
        }
    }
    deferred
}

// The fewest blocks that cover the need, volumes of unknown size last
pub(super) fn pick_recovery_volumes(
    deferred: &[usize],
    names: &[String],
    blocks_needed: u32,
) -> Vec<usize> {
    let mut counted = Vec::new();
    let mut uncounted = Vec::new();
    for &index in deferred {
        match volume_blocks(&names[index]) {
            Some(blocks) => counted.push((blocks, index)),
            None => uncounted.push(index),
        }
    }
    counted.sort_unstable();
    let mut picks = Vec::new();
    let mut remaining = blocks_needed.max(1);
    while remaining > 0 && !counted.is_empty() {
        let position = counted
            .iter()
            .position(|(blocks, _)| *blocks >= remaining)
            .unwrap_or_else(|| {
                let most = counted[counted.len() - 1].0;
                counted.partition_point(|(blocks, _)| *blocks < most)
            });
        let (blocks, index) = counted.remove(position);
        picks.push(index);
        remaining = remaining.saturating_sub(blocks);
    }
    if remaining > 0 {
        picks.extend(uncounted);
    }
    picks
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn file_roles_separate_par2_index_and_recovery_volumes() {
        for (name, role) in [
            ("movie.mkv", FileRole::Data),
            ("set.PAR2", FileRole::Par2Index),
            ("set.volume.par2", FileRole::Par2Index),
            (
                "set.vol00+01.par2",
                FileRole::Par2Volume { blocks: Some(1) },
            ),
            ("set.VOL3-7.par2", FileRole::Par2Volume { blocks: Some(7) }),
            ("set.vol5.par2", FileRole::Par2Volume { blocks: None }),
        ] {
            assert_eq!(file_role(name), role, "{name}");
        }
    }

    #[test]
    fn deferral_keeps_one_volume_when_the_set_has_no_index() {
        let names = ["a.bin", "a.vol1+2.par2", "a.vol0+1.par2"];
        assert_eq!(deferred_par2_volumes(&names), [1]);
        let names = ["a.par2", "a.vol1+2.par2", "a.vol0+1.par2"];
        assert_eq!(deferred_par2_volumes(&names), [1, 2]);
    }

    #[test]
    fn recovery_volume_picks_cover_the_need_with_the_fewest_blocks() {
        let names: Vec<String> = [
            "a.vol0+1.par2",
            "a.vol1+2.par2",
            "a.vol3+4.par2",
            "a.volx.par2",
        ]
        .iter()
        .chain(&["a.vol7.par2"])
        .map(|name| name.to_string())
        .collect();
        let picks = |need| pick_recovery_volumes(&[0, 1, 2, 4], &names, need);
        assert_eq!(picks(2), [1]);
        assert_eq!(picks(5), [2, 0]);
        assert_eq!(picks(100), [2, 1, 0, 4]);
    }
}
