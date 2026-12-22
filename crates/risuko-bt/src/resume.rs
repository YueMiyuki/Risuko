use super::create::FileStamp;
use super::torrent::bitfield_has;

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub enum KnownFiles {
    #[default]
    Unchecked,
    Complete(Vec<FileStamp>),
    Resumed(ResumeRecord),
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ResumeRecord {
    pub pieces: Vec<u8>,
    pub disk_state: [u8; 32],
}

impl ResumeRecord {
    pub(crate) fn piece_indices(&self, total: u32) -> Option<Vec<u32>> {
        if self.pieces.len() != total.div_ceil(8) as usize {
            return None;
        }
        let present = (0..total).filter(|&index| bitfield_has(&self.pieces, index));
        Some(present.collect())
    }
}

#[cfg(test)]
mod tests {
    use super::ResumeRecord;

    #[test]
    fn a_record_lists_its_pieces_only_for_the_right_torrent_size() {
        let record = ResumeRecord {
            pieces: vec![0b1010_0000, 0b0100_0000],
            disk_state: [0; 32],
        };
        assert_eq!(record.piece_indices(10), Some(vec![0, 2, 9]));
        assert_eq!(record.piece_indices(8), None);
        assert_eq!(record.piece_indices(17), None);
    }
}
