use super::*;
use serde_json::json;

#[test]
fn only_web_links_to_known_sites_are_media() {
    for uri in [
        "https://www.youtube.com/watch?v=abc",
        "https://youtu.be/abc",
        "https://www.youtube-nocookie.com/embed/abc",
        "https://m.twitch.tv/x",
        "  http://vimeo.com/1  ",
    ] {
        assert!(is_media_uri(uri), "{uri}");
    }
    for uri in [
        "https://example.com/video.mp4",
        "https://notyoutube.com/watch",
        "https://youtube.com.evil.test/",
        "ftp://youtube.com/a",
        "youtube.com/watch",
        "",
    ] {
        assert!(!is_media_uri(uri), "{uri}");
    }
    assert!(is_youtube_uri("https://www.youtube-nocookie.com/embed/abc"));
    assert!(!is_youtube_uri("https://vimeo.com/1"));
    assert!(is_http_media_url("https://example.com/page"));
    assert!(!is_http_media_url("file:///etc/passwd"));
}

#[test]
fn force_ytdlp_takes_the_usual_boolean_spellings() {
    let options = |value: Value| Map::from_iter([("force-ytdlp".to_string(), value)]);
    assert!(is_force_ytdlp(&options(json!(true))));
    assert!(is_force_ytdlp(&options(json!("1"))));
    assert!(!is_force_ytdlp(&options(json!("false"))));
    assert!(!is_force_ytdlp(&Map::new()));
}
