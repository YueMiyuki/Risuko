use super::*;

fn media_of(text: &str) -> MediaPlaylist {
    match parse(text.as_bytes(), "https://e.com/hls/a.m3u8") {
        Ok(Playlist::Media(media)) => media,
        other => panic!("expected a media playlist, got {}", other.is_ok()),
    }
}

fn error_of(text: &str) -> String {
    parse(text.as_bytes(), "https://e.com/a.m3u8")
        .err()
        .unwrap_or_default()
}

#[test]
fn m3u8_links_are_told_by_their_path() {
    for uri in [
        "https://example.com/video.m3u8?token=abc",
        "https://example.com/path/index.M3U8",
        "  https://example.com/video.m3u  ",
        "video.m3u8#x",
    ] {
        assert!(is_m3u8_uri(uri), "{uri}");
    }
    for uri in [
        "https://example.com/video.mp4",
        "https://example.com/m3u8/x",
        "",
    ] {
        assert!(!is_m3u8_uri(uri), "{uri}");
    }
}

#[test]
fn a_media_playlist_resolves_its_segments_against_its_own_link() {
    let media = media_of(
        "#EXTM3U\n#EXT-X-MEDIA-SEQUENCE:7\n#EXTINF:9,\nseg0.ts\n#EXTINF:9,\n/videos/seg1.ts\n\
         #EXTINF:3,\nhttps://other.com/seg2.ts\n#EXT-X-ENDLIST\n",
    );
    assert!(media.is_complete);
    assert_eq!(media.media_sequence, 7);
    let urls: Vec<&str> = media.segments.iter().map(|s| s.url.as_str()).collect();
    assert_eq!(
        urls,
        [
            "https://e.com/hls/seg0.ts",
            "https://e.com/videos/seg1.ts",
            "https://other.com/seg2.ts"
        ]
    );
}

#[test]
fn a_master_playlist_lists_variants_with_the_sound_they_lack() {
    let text = "#EXTM3U\n\
        #EXT-X-MEDIA:TYPE=AUDIO,GROUP-ID=\"aud\",NAME=\"en, us\",URI=\"en.m3u8\"\n\
        #EXT-X-MEDIA:TYPE=AUDIO,GROUP-ID=\"aud\",NAME=\"fr\",DEFAULT=YES,URI=\"fr.m3u8\"\n\
        #EXT-X-MEDIA:TYPE=AUDIO,GROUP-ID=\"aud\",NAME=\"notes\"\n\
        #EXT-X-MEDIA:TYPE=SUBTITLES,GROUP-ID=\"aud\",NAME=\"en\"\n\
        #EXT-X-MEDIA:TYPE=AUDIO,GROUP-ID=\"own\",NAME=\"en\",DEFAULT=YES\n\
        #EXT-X-MEDIA:TYPE=AUDIO,GROUP-ID=\"own\",NAME=\"fr\",URI=\"fr.m3u8\"\n\
        #EXT-X-STREAM-INF:BANDWIDTH=1000,CODECS=\"a,b\",AUDIO=\"aud\"\nv.m3u8\n\
        #EXT-X-STREAM-INF:BANDWIDTH=2000,AUDIO=\"own\"\nhigh.m3u8\n\
        #EXT-X-STREAM-INF:BANDWIDTH=64,AUDIO=\"aud\"\nfr.m3u8\n\
        #EXT-X-I-FRAME-STREAM-INF:BANDWIDTH=9999999,URI=\"iframe.m3u8\"\n";
    let Ok(Playlist::Master(variants)) = parse(text.as_bytes(), "https://e.com/m.m3u8") else {
        panic!("expected a master playlist");
    };
    let listed: Vec<_> = variants
        .iter()
        .map(|v| (v.url.as_str(), v.bandwidth, v.audio_url.as_deref()))
        .collect();
    assert_eq!(
        listed,
        [
            ("https://e.com/v.m3u8", 1000, Some("https://e.com/fr.m3u8")),
            ("https://e.com/high.m3u8", 2000, None),
            ("https://e.com/fr.m3u8", 64, None),
        ]
    );
}

#[test]
fn key_ivs_are_padded_on_the_left_and_bad_ones_are_refused() {
    let with_iv =
        |iv: &str| format!("#EXTM3U\n#EXT-X-KEY:METHOD=AES-128,URI=\"k\",IV={iv}\nseg.ts\n");
    let iv = media_of(&with_iv("0xABCDEF")).segments[0]
        .key
        .as_ref()
        .unwrap()
        .iv
        .unwrap();
    assert_eq!(iv[13..], [0xAB, 0xCD, 0xEF]);
    assert_eq!(iv[..13], [0; 13]);
    for bad in ["0x", "0xZZ", "0x+1", &"1".repeat(33)] {
        assert!(error_of(&with_iv(bad)).contains("invalid IV"), "{bad}");
    }
}

#[test]
fn what_cannot_be_downloaded_is_refused() {
    for key in [
        "#EXT-X-KEY:METHOD=SAMPLE-AES,URI=\"k\"",
        "#EXT-X-KEY:METHOD=AES-128,URI=\"skd://x\",KEYFORMAT=\"com.apple.streamingkeydelivery\"",
        "#EXT-X-KEY:METHOD=AES-128",
    ] {
        let error = error_of(&format!("#EXTM3U\n{key}\nseg.ts\n"));
        assert!(error.contains("Unsupported HLS encryption"), "{key}");
    }
    let fmp4 = "#EXTM3U\n#EXT-X-MAP:URI=\"init.mp4\"\nseg1.m4s\n";
    assert!(error_of(fmp4).contains("EXT-X-MAP"));
    assert!(error_of("seg.ts\n").contains("missing #EXTM3U"));
}

#[test]
fn byte_range_offsets_follow_on_within_one_file() {
    let media = media_of(
        "#EXTM3U\n#EXT-X-BYTERANGE:100@0\na.ts\n#EXT-X-BYTERANGE:50\na.ts\n\
         #EXT-X-BYTERANGE:70\nb.ts\n",
    );
    let offsets: Vec<u64> = media
        .segments
        .iter()
        .map(|s| s.byte_range.unwrap().offset)
        .collect();
    assert_eq!(offsets, [0, 100, 0]);
}
