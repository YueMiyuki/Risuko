use serde_json::{json, Value};

use super::*;

fn results(hits: Vec<Value>) -> Results {
    let mut results = Results::default();
    results.add(
        hits.into_iter()
            .map(|hit| serde_json::from_value(hit).expect("hit"))
            .collect(),
    );
    results
}

fn sample() -> Results {
    results(vec![
        json!({"username": "slow", "slotFree": false, "uploadSpeed": 100, "queueLength": 9,
        "files": [
            {"path": "Music\\C\\02.mp3", "size": 6, "bitrate": 320},
            {"path": "Music\\A\\01.mp3", "size": 5, "bitrate": 128},
        ]}),
        json!({"username": "fast", "slotFree": true, "uploadSpeed": 9000, "queueLength": 0,
        "files": [
            {"path": "Lossless\\B\\01.flac", "size": 50},
            {"path": "Lossless\\B\\cover.jpg", "size": 1},
        ]}),
        json!({"username": "slow", "slotFree": false, "uploadSpeed": 100, "queueLength": 9,
            "files": [{"path": "Music\\A\\00.mp3", "size": 7, "bitrate": 256}]}),
    ])
}

fn paths<'a>(results: &'a Results, listing: &Listing) -> Vec<&'a str> {
    let shown = listing.shown.iter();
    shown.map(|id| results.files[*id].path.as_str()).collect()
}

#[test]
fn answers_of_one_user_merge_and_list_by_folder_and_name() {
    let results = sample();
    let listing = results.listing(&Filters::default(), SortKey::Name, true);
    assert_eq!(
        paths(&results, &listing),
        [
            "Lossless\\B\\01.flac",
            "Lossless\\B\\cover.jpg",
            "Music\\A\\00.mp3",
            "Music\\A\\01.mp3",
            "Music\\C\\02.mp3",
        ]
    );
    assert_eq!(listing.users, [(1, 0..2), (0, 2..5)]);
    assert_eq!(listing.rows.len(), 2 + 3 + 5);
}

#[test]
fn filters_hide_files_and_empty_groups_and_sorting_counts_what_is_left() {
    let mut results = sample();
    let mut filters = Filters::default();
    filters.toggle(Format::Mp3);
    filters.min_bitrate = 256;
    let listing = results.listing(&filters, SortKey::Files, false);
    assert_eq!(listing.users, [(0, 0..2)]);
    let first = |sort: SortKey| {
        let listing = results.listing(&Filters::default(), sort, sort.starts_ascending());
        listing.users[0].0
    };
    assert_eq!(first(SortKey::Speed), 1);
    assert_eq!(first(SortKey::Queue), 1);
    assert_eq!(first(SortKey::Files), 0);
    results.open_all(false);
    let closed = results.listing(&Filters::default(), SortKey::Speed, false);
    assert_eq!((closed.rows.len(), closed.shown.len()), (2, 5));
}
