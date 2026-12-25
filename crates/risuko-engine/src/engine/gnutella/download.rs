use std::path::{Path, PathBuf};
use std::sync::atomic::Ordering;

use super::link::{
    expected_sha1, expected_tree_root, is_gnutella_uri, parse_gnutella_uri, wire_safe, SourceAddr,
    UrnLink,
};
use super::swarm::{self, SwarmFetch, Tuning};
use crate::engine::g2::{is_g2_uri, parse_g2_uri};
use crate::engine::job::Job;
use crate::engine::segmented::{self, map_path_for, part_path_for, read_map};

struct Wanted {
    link: UrnLink,
    default_name: &'static str,
}

fn wanted(uri: &str) -> Option<Wanted> {
    let (link, default_name) = if is_g2_uri(uri) {
        (parse_g2_uri(uri), "g2-download")
    } else {
        (parse_gnutella_uri(uri), "gnutella-download")
    };
    Some(Wanted {
        link: link?,
        default_name,
    })
}

impl Wanted {
    fn out_path(&self, dir: &str, chosen: Option<&str>, urn: &str) -> PathBuf {
        let name = match chosen.unwrap_or(&self.link.file_name) {
            "" => urn.trim_start_matches("urn:sha1:"),
            name => name,
        };
        Path::new(dir).join(crate::engine::util::safe_filename(name, self.default_name))
    }
}

fn read_link(uri: &str) -> Result<(Wanted, String), String> {
    let is_g2 = is_g2_uri(uri);
    let message = |gnutella: &str, g2: &str| {
        if is_g2 {
            format!("invalid URI: {g2}")
        } else {
            gnutella.to_string()
        }
    };
    if !is_g2 && !is_gnutella_uri(uri) {
        return Err(format!("not a Gnutella URI: {uri}"));
    }
    let wanted = wanted(uri).ok_or_else(|| message("invalid gnutella URI", "invalid g2 URI"))?;
    let urn = wanted.link.urn.clone().ok_or_else(|| {
        message(
            "Gnutella URI missing urn:sha1: parameter",
            "G2 URI missing sha1/urn",
        )
    })?;
    if wanted.link.file_size == 0 {
        return Err(message(
            "Gnutella URI missing xl/size parameter",
            "G2 URI missing xl/size",
        ));
    }
    Ok((wanted, urn))
}

// A hash that cannot be read would leave the finished file unchecked
fn check_link(urn: &str, sources: &[SourceAddr]) -> Result<(), String> {
    if !wire_safe(urn) || !sources.iter().all(SourceAddr::wire_safe) {
        return Err("invalid URI: the link contains a space or a line break".into());
    }
    let bitprint = urn.to_ascii_lowercase().starts_with("urn:bitprint:");
    if expected_sha1(urn).is_none() || (bitprint && expected_tree_root(urn).is_none()) {
        return Err("invalid URI: the link needs a valid sha1 or bitprint hash".into());
    }
    Ok(())
}

// 2.1.0 named every nameless N2R link "N2R", so its partial file moves to the hash name
async fn adopt_n2r_part(dir: &str, named: &Path, size: u64, urn: &str) {
    let old = part_path_for(&Path::new(dir).join("N2R"));
    let new = part_path_for(named);
    if tokio::fs::try_exists(&new).await.unwrap_or(true) {
        return;
    }
    let Ok(map) = tokio::fs::read(map_path_for(&old)).await else {
        return;
    };
    if read_map(&map, size, urn).is_some() && tokio::fs::rename(&old, &new).await.is_ok() {
        let _ = tokio::fs::rename(map_path_for(&old), map_path_for(&new)).await;
    }
}

pub(crate) async fn run_gnutella_download(job: &Job) -> Result<PathBuf, String> {
    let proxy = job.options.p2p_proxy_connector()?;
    let (wanted, urn) = read_link(job.uri())?;
    let size = wanted.link.file_size;
    job.progress.total.store(size, Ordering::Relaxed);
    if job.cancel.is_cancelled() {
        return Err("cancelled".into());
    }
    let sources = wanted.link.sources(&urn);
    check_link(&urn, &sources)?;
    // The partial file keeps the link's name, so a chosen name does not lose the resume data
    let named = wanted.out_path(&job.dir, None, &urn);
    if wanted.link.file_name.is_empty() {
        adopt_n2r_part(&job.dir, &named, size, &urn).await;
    }
    let fetch = SwarmFetch {
        sources,
        urn: &urn,
        file_size: size,
        named_path: &named,
        out_path: &wanted.out_path(&job.dir, segmented::chosen_name(job), &urn),
        auto_rename: job.options.get_bool("auto-file-renaming").unwrap_or(true),
        tuning: Tuning::default(),
    };
    segmented::with_speed(
        swarm::fetch(job, fetch, proxy),
        &job.progress.completed,
        &job.progress.speed,
    )
    .await
}

pub(crate) fn partial_path_for_uri(uri: &str, dir: &str) -> Option<PathBuf> {
    let wanted = wanted(uri)?;
    let urn = wanted.link.urn.as_deref()?;
    Some(part_path_for(&wanted.out_path(dir, None, urn)))
}

pub(crate) fn content_for_uri(uri: &str) -> Option<(u64, String)> {
    let link = wanted(uri)?.link;
    Some((link.file_size, link.urn?))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::engine::gnutella::link::urn_of;
    use crate::engine::segmented::RangeSet;

    #[test]
    fn partial_path_matches_the_fetch_target() {
        for (uri, part) in [
            (
                "gnutella://h:6346/?urn=urn:sha1:ABCDEF&dn=a%2Fb.bin&xl=10",
                Some("/d/a_b.bin.part"),
            ),
            (
                "g2://h:6346/sha1/ABCDEF?xl=10&dn=foo.bin",
                Some("/d/foo.bin.part"),
            ),
            (
                "gnutella://h:6346/uri-res/N2R?urn:sha1:ABCDEF&xl=10",
                Some("/d/ABCDEF.part"),
            ),
            ("g2://h:6346/", None),
        ] {
            assert_eq!(
                partial_path_for_uri(uri, "/d"),
                part.map(PathBuf::from),
                "{uri}"
            );
        }
    }

    #[test]
    fn a_link_whose_hash_cannot_be_read_is_refused() {
        let source = vec![SourceAddr::n2r("h".into(), 6346, "x")];
        let sha1 = urn_of(b"data");
        let digest = sha1.trim_start_matches("urn:sha1:");
        let tiger = crate::engine::adc::proto::base32(&[7u8; 24]);
        let bitprint = format!("urn:bitprint:{digest}.{tiger}");
        for good in [&sha1, &bitprint, &sha1.to_ascii_uppercase()] {
            assert!(check_link(good, &source).is_ok(), "{good}");
        }
        let half = format!("urn:bitprint:{digest}.SHORT");
        for bad in [
            "urn:sha1:SHORT",
            "urn:md5:0123456789abcdef0123456789abcdef",
            "garbage",
            "urn:bitprint:ABC.DEF",
            half.as_str(),
            "urn:sha1:A B",
            "urn:sha1:A\r\nX: 1",
        ] {
            assert!(check_link(bad, &source).is_err(), "{bad}");
        }
        let injected = vec![SourceAddr {
            host: "h".into(),
            port: 1,
            target: "/a\r\nX: 1".into(),
        }];
        assert!(check_link(&sha1, &injected).is_err());
    }

    #[tokio::test]
    async fn a_partial_the_last_release_named_n2r_is_taken_over() {
        let dir = tempfile::tempdir().unwrap();
        let text = dir.path().to_str().unwrap();
        let old = part_path_for(&dir.path().join("N2R"));
        let named = dir.path().join("HASH");
        let mut done = RangeSet::default();
        done.insert(0, 4);
        std::fs::write(&old, [1u8; 8]).unwrap();
        std::fs::write(
            map_path_for(&old),
            br#"{"size":8,"urn":"urn:sha1:HASH","done":[[0,4]]}"#,
        )
        .unwrap();

        adopt_n2r_part(text, &named, 8, "urn:sha1:OTHER").await;
        assert!(old.exists(), "another file's partial stays");
        adopt_n2r_part(text, &named, 8, "urn:sha1:HASH").await;
        let new = part_path_for(&named);
        assert!(!old.exists() && !map_path_for(&old).exists());
        let map = std::fs::read(map_path_for(&new)).unwrap();
        assert_eq!(read_map(&map, 8, "urn:sha1:HASH"), Some(done));
    }
}
