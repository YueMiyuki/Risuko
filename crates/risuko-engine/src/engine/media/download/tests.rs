use super::*;

#[test]
fn only_marked_lines_and_real_skip_reports_count() {
    let mark = "__m__";
    assert_eq!(
        parse("__m__DEST /a.mp4\r", mark),
        Line::Destination("/a.mp4")
    );
    assert_eq!(parse("__m__PATH/a.mkv", mark), Line::Finished("/a.mkv"));
    assert_eq!(
        parse("__m__PROG10 NA 2.5", mark),
        Line::Progress {
            done: Some(10),
            total: None,
            speed: Some(2)
        }
    );
    for skipped in [
        "[download] Skipping fragment 3 ...",
        "[download] fragment not found; Skipping fragment 12 ...",
    ] {
        assert_eq!(parse(skipped, mark), Line::SkippedPart, "{skipped}");
    }
    for other in [
        "PATH/etc/hosts",
        "[download] Downloading: Skipping fragment 3 ...",
        "[download] Skipping fragment x ...",
    ] {
        assert_eq!(parse(other, mark), Line::Other, "{other}");
    }
}

#[test]
fn a_second_stage_is_added_to_the_first() {
    let progress = Progress::default();
    let mut stages = Stages::default();
    stages.show(900_000, Some(1_000_000), &progress);
    stages.show(1_000_000, Some(1_000_000), &progress);
    stages.show(10, Some(200), &progress);
    assert_eq!(progress.completed.load(Ordering::Relaxed), 1_000_010);
    assert_eq!(progress.total.load(Ordering::Relaxed), 1_000_200);
}
