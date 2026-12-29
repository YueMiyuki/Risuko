use super::limits::ArchiveLimits;
use crate::engine::task::UsenetTaskSegment;

pub(super) fn segments_in_order(
    segments: &[UsenetTaskSegment],
) -> Result<Vec<&UsenetTaskSegment>, String> {
    if segments.is_empty() {
        return Err("cannot assemble a file with no segments".into());
    }
    let mut ordered: Vec<_> = segments.iter().collect();
    ordered.sort_by_key(|segment| segment.number);
    if ordered
        .windows(2)
        .any(|pair| pair[0].number == pair[1].number)
    {
        return Err("NZB file contains duplicate segment numbers".into());
    }
    Ok(ordered)
}

pub(super) fn article_bytes<'a>(
    segments: impl IntoIterator<Item = &'a UsenetTaskSegment>,
) -> Result<u64, String> {
    segments.into_iter().try_fold(0u64, |total, segment| {
        total
            .checked_add(segment.bytes)
            .ok_or_else(|| "NZB article byte count overflowed".to_string())
    })
}

pub(super) struct SizeBudget {
    limits: ArchiveLimits,
    reserved: u64,
}

impl SizeBudget {
    pub(super) fn new(limits: ArchiveLimits) -> Self {
        Self {
            limits,
            reserved: 0,
        }
    }

    pub(super) fn check_file(&self, size: u64) -> Result<(), String> {
        let limit = self.limits.max_entry_bytes;
        if size > limit {
            return Err(format!(
                "yEnc file size {size} exceeds the per-file limit of {limit} bytes"
            ));
        }
        Ok(())
    }

    pub(super) fn reserve(&mut self, size: u64, listed: u64) -> Result<(), String> {
        self.check_file(size)?;
        let ratio = self.limits.max_compression_ratio;
        if size > listed.saturating_mul(ratio) {
            return Err(format!(
                "archive limit: yEnc file declares {size} bytes for {listed} bytes of articles, above the {ratio}:1 ratio limit"
            ));
        }
        let limit = self.limits.max_expanded_bytes;
        let total = self.reserved.saturating_add(size);
        if total > limit {
            return Err(format!(
                "yEnc task size {total} exceeds the task limit of {limit} bytes"
            ));
        }
        self.reserved = total;
        Ok(())
    }
}
