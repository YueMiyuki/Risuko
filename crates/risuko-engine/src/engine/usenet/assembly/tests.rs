use std::path::Path;

use super::*;
use crate::engine::usenet::budget::segments_in_order;
use crate::engine::usenet::claim::claim_output;
use crate::engine::usenet::limits::ArchiveLimits;

fn segment(number: u32, bytes: u64) -> UsenetTaskSegment {
    UsenetTaskSegment {
        number,
        bytes,
        message_id: format!("{number}@t"),
    }
}

fn part(data: &[u8], start: u64, size: u64) -> DecodedYencPart {
    DecodedYencPart {
        data: data.to_vec(),
        range: start..start + data.len() as u64,
        file_size: Some(size),
        has_explicit_range: true,
    }
}

fn budget(per_file: u64, task: u64) -> SizeBudget {
    let mut limits = ArchiveLimits::desktop_defaults();
    limits.max_entry_bytes = per_file;
    limits.max_expanded_bytes = task;
    SizeBudget::new(limits)
}

async fn open<'a>(
    dir: &Path,
    segments: &'a [UsenetTaskSegment],
    budget: &mut SizeBudget,
) -> Result<FileAssembly<'a>, String> {
    let segments = segments_in_order(segments)?;
    let manifest = manifest_sha256(&segments);
    let claim = claim_output(dir, "a.bin", &manifest).await?;
    FileAssembly::open(claim, segments, budget).await
}

// Writes the given parts by segment number, the others count as unavailable
async fn run(
    dir: &Path,
    segments: &[UsenetTaskSegment],
    parts: Vec<(u32, DecodedYencPart)>,
) -> (Vec<u32>, Assembled) {
    let mut budget = budget(1024, 1024);
    let mut assembly = open(dir, segments, &mut budget).await.unwrap();
    let asked: Vec<_> = assembly.missing();
    let mut parts: BTreeMap<_, _> = parts.into_iter().collect();
    for segment in &asked {
        match parts.remove(&segment.number) {
            Some(part) => assembly.write(segment, part, &mut budget).await.unwrap(),
            None => assembly.miss(segment),
        }
    }
    let asked = asked.iter().map(|segment| segment.number).collect();
    (asked, assembly.finish().await.unwrap())
}

#[test]
fn a_file_needs_segments_with_distinct_numbers() {
    assert!(segments_in_order(&[]).is_err());
    assert!(segments_in_order(&[segment(1, 1), segment(1, 1)]).is_err());
}

#[tokio::test]
async fn a_missing_article_leaves_a_hole_and_only_it_is_asked_again() {
    let dir = tempfile::tempdir().unwrap();
    let output = dir.path().join("a.bin");
    let segments = [segment(1, 2), segment(2, 2), segment(3, 2)];

    let (_, first) = run(
        dir.path(),
        &segments,
        vec![(1, part(b"AB", 0, 6)), (3, part(b"EF", 4, 6))],
    )
    .await;
    assert!(!first.is_complete);
    assert_eq!(first.unavailable, [2]);
    assert_eq!(std::fs::read(first.part_path()).unwrap(), b"AB\0\0EF");
    assert!(!output.exists());
    drop(first);

    let (asked, second) = run(dir.path(), &segments, vec![(2, part(b"CD", 2, 6))]).await;
    assert_eq!(asked, [2]);
    assert!(second.is_complete);
    assert_eq!(std::fs::read(&output).unwrap(), b"ABCDEF");

    drop(second);

    let (asked, third) = run(dir.path(), &segments, Vec::new()).await;
    assert!(asked.is_empty() && third.is_complete);
}

#[tokio::test]
async fn parts_that_leave_a_gap_do_not_make_a_file() {
    let dir = tempfile::tempdir().unwrap();
    let segments = [segment(1, 2), segment(2, 2)];

    let (_, assembled) = run(
        dir.path(),
        &segments,
        vec![(1, part(b"AB", 0, 6)), (2, part(b"EF", 4, 6))],
    )
    .await;

    assert!(!assembled.is_complete);
    assert!(!assembled.output.exists());
}

#[tokio::test]
async fn parts_may_not_overlap_or_disagree() {
    let dir = tempfile::tempdir().unwrap();
    let segments = [segment(1, 4), segment(2, 4)];
    let mut budget = budget(1024, 1024);
    let mut assembly = open(dir.path(), &segments, &mut budget).await.unwrap();
    assembly
        .write(&segments[0], part(b"ABCD", 0, 8), &mut budget)
        .await
        .unwrap();

    for (bad, message) in [
        (part(b"XY", 2, 8), "overlaps"),
        (part(b"XY", 4, 9), "disagree"),
        (part(b"XY", 7, 8), "exceeds the assembled file size"),
    ] {
        let error = assembly.write(&segments[1], bad, &mut budget).await;
        assert!(error.clone().unwrap_err().contains(message), "{error:?}");
    }
}

#[tokio::test]
async fn a_size_beyond_the_limits_is_refused_before_the_file_grows() {
    let dir = tempfile::tempdir().unwrap();
    let segments = [segment(1, 1)];
    let mut ratio = ArchiveLimits::desktop_defaults();
    ratio.max_compression_ratio = 6;
    let offset = DecodedYencPart {
        data: b"A".to_vec(),
        range: 6..7,
        file_size: None,
        has_explicit_range: true,
    };
    for (mut budget, bad, message) in [
        (budget(6, 12), part(b"A", 0, 7), "per-file limit"),
        (budget(6, 12), offset, "per-file limit"),
        (budget(12, 6), part(b"A", 0, 7), "task limit"),
        (SizeBudget::new(ratio), part(b"A", 0, 7), "ratio limit"),
    ] {
        let mut assembly = open(dir.path(), &segments, &mut budget).await.unwrap();
        let error = assembly.write(&segments[0], bad, &mut budget).await;
        assert!(error.clone().unwrap_err().contains(message), "{error:?}");
        assembly.checkpoint(false).await.unwrap();
        let part = partial_path(assembly.output());
        assert_eq!(std::fs::metadata(part).unwrap().len(), 0);
    }
    // A refused size is not remembered for the next run
    open(dir.path(), &segments, &mut budget(6, 6))
        .await
        .unwrap();
}

#[tokio::test]
async fn a_finished_file_that_changed_is_fetched_again_where_it_differs() {
    let dir = tempfile::tempdir().unwrap();
    let output = dir.path().join("a.bin");
    let segments = [segment(1, 2), segment(2, 2)];
    let whole = vec![(1, part(b"AB", 0, 4)), (2, part(b"CD", 2, 4))];
    drop(run(dir.path(), &segments, whole).await);
    std::fs::write(&output, b"ABxx").unwrap();

    let (asked, assembled) = run(dir.path(), &segments, vec![(2, part(b"CD", 2, 4))]).await;

    assert_eq!(asked, [2]);
    assert!(assembled.is_complete);
    assert_eq!(std::fs::read(&output).unwrap(), b"ABCD");
}

#[tokio::test]
async fn a_promoted_file_without_its_receipts_goes_back_to_being_a_part() {
    let dir = tempfile::tempdir().unwrap();
    let output = dir.path().join("a.bin");
    let segments = [segment(1, 2), segment(2, 2)];
    let (_, first) = run(dir.path(), &segments, vec![(1, part(b"AB", 0, 4))]).await;
    drop(first);
    // The program stopped between renaming and nothing else kept the part
    std::fs::rename(partial_path(&output), &output).unwrap();

    let (asked, second) = run(dir.path(), &segments, Vec::new()).await;

    assert_eq!(asked, [2]);
    assert_eq!(std::fs::read(second.part_path()).unwrap(), b"AB\0\0");
    assert!(!output.exists());
}

#[tokio::test]
async fn a_repaired_file_is_known_by_its_size() {
    let dir = tempfile::tempdir().unwrap();
    let output = dir.path().join("a.bin");
    let segments = [segment(1, 2), segment(2, 2)];
    let (_, damaged) = run(dir.path(), &segments, vec![(1, part(b"AB", 0, 4))]).await;
    std::fs::write(&output, b"ABCD").unwrap();
    damaged.mark_repaired().await.unwrap();
    std::fs::remove_file(damaged.part_path()).unwrap();
    drop(damaged);

    let (asked, again) = run(dir.path(), &segments, Vec::new()).await;
    assert!(asked.is_empty() && again.is_complete);
    drop(again);

    std::fs::write(&output, b"ABC").unwrap();
    let error = open(dir.path(), &segments, &mut budget(64, 64)).await;
    assert!(error.err().unwrap().contains("does not match"));
}
