use super::*;
use risuko_http::header::HeaderValue;

fn disposition(value: &str) -> Option<String> {
    let mut headers = HeaderMap::new();
    headers.insert(
        "content-disposition",
        HeaderValue::from_bytes(value.as_bytes()).unwrap(),
    );
    filename_from_content_disposition(&headers)
}

#[test]
fn content_disposition_names() {
    for (header, name) in [
        ("attachment; filename=\"my file.zip\"", "my file.zip"),
        ("attachment; filename=report.pdf", "report.pdf"),
        ("attachment; filename=\"a;b.zip\"; size=1", "a;b.zip"),
        ("attachment; FILENAME=\"x.bin\"", "x.bin"),
        (
            "attachment; filename*=UTF-8''na%C3%AFve.txt; filename=plain.txt",
            "na\u{ef}ve.txt",
        ),
        ("attachment; filename=\"../../etc/passwd\"", "passwd"),
    ] {
        assert_eq!(disposition(header).as_deref(), Some(name), "{header}");
    }
    assert_eq!(disposition("inline"), None);
}

#[test]
fn names_from_a_link() {
    for (uri, name) in [
        ("http://example.com", "download"),
        ("http://example.com/", "download"),
        ("http://example.com/dir/a%20b.iso?x=1.2#y.z", "a b.iso"),
        ("http://example.com/plain", "download"),
    ] {
        assert_eq!(infer_filename_from_uri(uri), name, "{uri}");
    }
    assert_eq!(
        initial_part_path("/d", "", "http://h.test/f.bin"),
        Path::new("/d/f.bin.part")
    );
    assert_eq!(
        initial_part_path("/d", "x.part", "http://h.test/f.bin"),
        Path::new("/d/x.part")
    );
}

#[test]
fn an_unfinished_file_that_2_1_0_named_after_the_host_is_found() {
    let dir = tempfile::tempdir().unwrap();
    let dir = dir.path();
    let uri = "http://example.com";
    assert_eq!(link_name(dir, uri), "download");
    fs::write(dir.join("example.com.part"), b"x").unwrap();
    assert_eq!(link_name(dir, uri), "example.com");
}

#[test]
fn outside_names_cannot_leave_the_folder_or_overflow() {
    assert_eq!(sanitize_filename(".."), "download");
    assert_eq!(sanitize_filename("a/b/c.txt"), "c.txt");
    assert_eq!(sanitize_filename("a\nb\u{202e}c"), "a_b_c");
    let long = sanitize_filename(&"\u{e9}".repeat(400));
    assert!(long.len() <= MAX_FILENAME_BYTES, "{}", long.len());
}

#[test]
fn a_better_name_never_leaves_saved_bytes_behind() {
    let dir = tempfile::tempdir().unwrap();
    let dir = dir.path();
    let better = |suggested| better_name(dir, "file", suggested, Some("image/png"));
    let named = |name: &str| Some((name.to_string(), part_path(dir, name)));
    assert_eq!(better(Some("cat.jpg")), named("cat.jpg"));
    assert_eq!(better(None), named("file.png"));

    // Another download's part keeps its name to itself
    fs::write(dir.join("cat.jpg.part"), b"x").unwrap();
    assert_eq!(better(Some("cat.jpg")), named("file.png"));
    // Our own bytes keep their part, only the finished name changes
    fs::write(dir.join("file.part"), b"x").unwrap();
    assert_eq!(
        better(Some("dog.jpg")),
        Some(("file.png".to_string(), part_path(dir, "file")))
    );
}

#[test]
fn a_content_type_only_completes_a_name_without_an_extension() {
    let extended = |name, mime| with_extension_for(name, Some(mime));
    assert_eq!(extended("photo", "image/png").as_deref(), Some("photo.png"));
    assert_eq!(
        extended("photo.part", "image/png").as_deref(),
        Some("photo.png")
    );
    assert_eq!(extended("photo.gif", "image/png"), None);
    assert_eq!(extended("photo", "application/x-unknown"), None);
}
