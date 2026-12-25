use super::*;

#[test]
fn parts_directory_name_is_not_a_safe_component() {
    assert!(!is_safe_component(".risuko-parts"));
    assert!(!is_safe_component(".Risuko-Parts"));
    assert!(!is_safe_component(".risuko-parts."));
    assert!(!is_safe_component(".risuko-parts "));
    assert!(!is_safe_component(".RISUKO-PARTS. ."));
    assert!(is_safe_component("risuko-parts"));
    assert!(is_safe_component(".risuko-parts.d"));
    assert!(sanitize_windows_component(".risuko-parts. ").eq_ignore_ascii_case(PARTS_DIR));
}

#[test]
fn rejects_drive_prefix_names() {
    for name in ["C:", "c:x", "Z:evil.dll"] {
        let bytes = synth_single_file(name, 16 * 1024, 100_000);
        assert_eq!(parse_torrent(&bytes).is_err(), cfg!(windows), "{name}");
    }
    let bytes = synth_single_file("a\0b", 16 * 1024, 100_000);
    assert!(parse_torrent(&bytes).is_err());
    let bytes = synth_single_file("Ep 1: Title.mkv", 16 * 1024, 100_000);
    assert!(parse_torrent(&bytes).is_ok());
}

#[test]
fn sanitizes_windows_components() {
    assert_eq!(sanitize_windows_component("Ep 1: T?.mkv"), "Ep 1_ T_.mkv");
    assert_eq!(sanitize_windows_component("con.txt"), "_con.txt");
    assert_eq!(sanitize_windows_component("LPT3"), "_LPT3");
    assert_eq!(sanitize_windows_component("a. ."), "a");
    assert_eq!(sanitize_windows_component("..."), "_");
    assert_eq!(sanitize_windows_component("COM10"), "COM10");
    assert_eq!(sanitize_windows_component("conin$"), "_conin$");
    assert_eq!(sanitize_windows_component("CONOUT$.log"), "_CONOUT$.log");
    assert_eq!(sanitize_windows_component("COM¹"), "_COM¹");
    assert_eq!(sanitize_windows_component("lpt³.txt"), "_lpt³.txt");
    assert_eq!(sanitize_windows_component("COM0"), "COM0");
    assert_eq!(sanitize_windows_component("COM⁴"), "COM⁴");
    assert_eq!(sanitize_windows_component("CONIN"), "CONIN");
}

#[test]
fn non_utf8_names_use_alternates_or_lossy() {
    let mut info = vec![
        (b"length".to_vec(), Value::Int(10)),
        (b"name".to_vec(), Value::Bytes(vec![0xb9, 0xfe, b'x'])),
        (b"piece length".to_vec(), Value::Int(16 * 1024)),
        (b"pieces".to_vec(), Value::Bytes(vec![0u8; 20])),
    ];
    let lossy = validate_info(&Value::Dict(info.clone())).unwrap();
    assert!(lossy.name.ends_with('x'));
    info.push((b"name.utf-8".to_vec(), Value::Bytes(b"good".to_vec())));
    let preferred = validate_info(&Value::Dict(info)).unwrap();
    assert_eq!(preferred.name, "good");
}

#[test]
fn dedupe_numbers_later_duplicates_and_skips_taken_names() {
    let mut paths: Vec<Vec<String>> = [
        "d/a.txt",
        "d/a.txt",
        "d/a (1).txt",
        "d/a.txt",
        ".hid",
        ".hid",
    ]
    .iter()
    .map(|p| p.split('/').map(String::from).collect())
    .collect();
    let skip = vec![false; paths.len()];
    dedupe_paths(&mut paths, &skip);
    let got: Vec<String> = paths.iter().map(|p| p.join("/")).collect();
    assert_eq!(
        got,
        [
            "d/a.txt",
            "d/a (2).txt",
            "d/a (1).txt",
            "d/a (3).txt",
            ".hid",
            ".hid (1)"
        ]
    );
    let mut again = paths.clone();
    dedupe_paths(&mut again, &skip);
    assert_eq!(again, paths);
}

#[test]
fn duplicates_that_fit_are_numbered_as_in_earlier_versions() {
    let name = "Show.S01 - a title that goes on far past its last dot";
    let mut paths = vec![vec![name.to_string()]; 2];
    dedupe_paths(&mut paths, &[]);
    assert_eq!(
        paths[1],
        ["Show (1).S01 - a title that goes on far past its last dot"]
    );
}

#[test]
fn dedupe_never_counts_padding() {
    let mut paths = vec![
        vec![".pad".to_string(), "5".to_string()],
        vec![".pad".to_string(), "5".to_string()],
    ];
    dedupe_paths(&mut paths, &[true, true]);
    assert_eq!(paths[0], paths[1]);
}

#[test]
fn dedupe_folds_case_only_where_the_filesystem_does() {
    let mut paths = vec![vec!["A.txt".to_string()], vec!["a.txt".to_string()]];
    dedupe_paths(&mut paths, &[false, false]);
    if storage_ignores_case() {
        assert_eq!(paths[1], vec!["a (1).txt".to_string()]);
    } else {
        assert_eq!(paths[1], vec!["a.txt".to_string()]);
    }
}

#[test]
fn invisible_format_characters_are_replaced_in_disk_names() {
    assert_eq!(fs_component("report\u{202E}gpj.exe"), "report_gpj.exe");
    assert_eq!(fs_component("a\u{200B}b\u{FEFF}c"), "a_b_c");
    #[cfg(not(windows))]
    {
        let plain = fs_component("plain name.txt");
        assert!(matches!(plain, std::borrow::Cow::Borrowed(_)));
        assert_eq!(plain, "plain name.txt");
    }
}

#[test]
fn a_file_named_like_the_folder_of_another_file_is_renamed() {
    let path = |parts: &[&str]| parts.iter().map(|p| p.to_string()).collect::<Vec<_>>();
    let mut paths = vec![path(&["docs", "a.txt"]), path(&["docs"])];
    dedupe_paths(&mut paths, &[false, false]);
    assert_eq!(paths, [path(&["docs", "a.txt"]), path(&["docs (1)"])]);

    let mut paths = vec![
        path(&["a\u{200B}"]),
        path(&["a_", "x.txt"]),
        path(&["a_ (1)", "y.txt"]),
    ];
    dedupe_paths(&mut paths, &[false, false, false]);
    assert_eq!(paths[0], path(&["a\u{200B} (2)"]));
    assert_eq!(paths[1], path(&["a_", "x.txt"]));
    assert_eq!(paths[2], path(&["a_ (1)", "y.txt"]));
}

#[test]
fn the_earlier_disk_name_keeps_invisible_format_characters() {
    let name = "report\u{202E}gpj.exe";
    if cfg!(windows) {
        assert_eq!(legacy_fs_component("a:b\u{200B}"), "a_b\u{200B}");
        // Earlier versions wrote this one without the prefix
        assert_eq!(legacy_fs_component("CON .txt"), "CON .txt");
        assert_eq!(fs_component("CON .txt"), "_CON .txt");
    } else {
        assert_eq!(legacy_fs_component(name), name);
    }
    assert_eq!(legacy_fs_component("plain"), fs_component("plain"));
    assert_ne!(legacy_fs_component(name), fs_component(name));
}

#[test]
fn names_that_differ_only_by_an_invisible_character_do_not_collide() {
    let mut paths = vec![
        vec!["a\u{202E}.txt".to_string()],
        vec!["a_.txt".to_string()],
    ];
    dedupe_paths(&mut paths, &[false, false]);
    assert_ne!(disk_path_key(&paths[0]), disk_path_key(&paths[1]));
    assert_eq!(paths[1], vec!["a_ (1).txt".to_string()]);
}

#[test]
fn v1_lossy_name_collisions_get_unique_paths() {
    let bytes = v1_multi(&[
        (&[b"d", b"a\xff.txt"], 100, false),
        (&[b".pad", b"1"], 10, true),
        (&[b".pad", b"1"], 10, true),
        (&[b"d", b"a\xfe.txt"], 100, false),
    ]);
    let meta = parse_torrent(&bytes).unwrap();
    assert_eq!(
        names(&meta.info.files),
        ["d/a\u{fffd}.txt", ".pad/1", ".pad/1", "d/a\u{fffd} (1).txt"]
    );
    let details: Vec<String> = meta.info.iter_file_details().map(|d| d.filename).collect();
    assert_eq!(details[3], "d/a\u{fffd} (1).txt");
    let again = parse_torrent(&bytes).unwrap();
    assert_eq!(names(&again.info.files), names(&meta.info.files));
}

#[test]
fn pure_v2_lossy_name_collisions_get_unique_paths() {
    let info = Value::Dict(vec![
        (
            b"file tree".to_vec(),
            Value::Dict(vec![
                (b"a\xfe.txt".to_vec(), v2_leaf(100)),
                (b"a\xff.txt".to_vec(), v2_leaf(200)),
            ]),
        ),
        (b"meta version".to_vec(), Value::Int(2)),
        (b"name".to_vec(), Value::Bytes(b"root".to_vec())),
        (b"piece length".to_vec(), Value::Int(16384)),
    ]);
    let top = Value::Dict(vec![(b"info".to_vec(), info)]);
    let meta = parse_torrent(&encode_to_vec(&top)).unwrap();
    let shown: Vec<String> = meta
        .info
        .iter_file_details()
        .filter(|d| !d.padding)
        .map(|d| d.filename)
        .collect();
    assert_eq!(shown, ["a\u{fffd}.txt", "a\u{fffd} (1).txt"]);
}

#[test]
fn hybrid_uses_the_deduped_v1_layout() {
    let v1 = v1_multi(&[
        (&[b"x\xfe"], 100, false),
        (&[b".pad", b"16284"], 16284, true),
        (&[b"x\xff"], 100, false),
    ]);
    let bytes = hybrid_bytes(
        &v1,
        vec![(b"x\xfe", v2_leaf(100)), (b"x\xff", v2_leaf(100))],
    );
    let meta = parse_torrent(&bytes).unwrap();
    assert!(matches!(meta.meta_version, MetaVersion::Hybrid));
    assert_eq!(
        names(&meta.info.files),
        ["x\u{fffd}", ".pad/16284", "x\u{fffd} (1)"]
    );
}

#[test]
fn backslashes_in_names_and_path_components_are_replaced() {
    let multi = v1_multi(&[(&[b"dir\\file.txt"], 100, false)]);
    let meta = parse_torrent(&multi).unwrap();
    assert_eq!(names(&meta.info.files), ["dir_file.txt"]);

    let single = synth_single_file("a\\b.bin", 16 * 1024, 100);
    let meta = parse_torrent(&single).unwrap();
    assert_eq!(meta.info.name, "a_b.bin");
    assert_eq!(names(&meta.info.files), ["a_b.bin"]);

    let bytes = v2_info_bytes(b"root", vec![(b"x\\y", v2_leaf(10))]);
    let meta = parse_torrent(&bytes).unwrap();
    assert_eq!(names(&meta.info.files), ["x_y"]);
}

#[test]
fn backslash_replacement_keeps_hybrid_views_comparable() {
    let v1 = v1_multi(&[(&[b"d\\a"], 100, false)]);
    let bytes = hybrid_bytes(&v1, vec![(b"d\\a", v2_leaf(100))]);
    let meta = parse_torrent(&bytes).unwrap();
    assert_eq!(names(&meta.info.files), ["d_a"]);
}

#[test]
fn dedupe_handles_many_identical_paths_in_linear_time() {
    let count = 10_000;
    let mut paths = vec![vec!["a".to_string()]; count];
    let started = std::time::Instant::now();
    dedupe_paths(&mut paths, &[]);
    assert!(started.elapsed() < std::time::Duration::from_secs(5));
    let unique: HashSet<String> = paths.iter().map(|p| p.join("/")).collect();
    assert_eq!(unique.len(), count);
    assert_eq!(paths[0], ["a"]);
    assert_eq!(paths[1], ["a (1)"]);
    assert_eq!(paths[count - 1], [format!("a ({})", count - 1)]);
}

#[test]
fn dedupe_skips_preexisting_numbered_names_without_rescanning() {
    let count = 5_000;
    let mut paths: Vec<Vec<String>> = (1..=count).map(|n| vec![format!("a ({n})")]).collect();
    paths.push(vec!["a".to_string()]);
    paths.extend((0..count).map(|_| vec!["a".to_string()]));
    let started = std::time::Instant::now();
    dedupe_paths(&mut paths, &[]);
    assert!(started.elapsed() < std::time::Duration::from_secs(5));
    let unique: HashSet<String> = paths.iter().map(|p| p.join("/")).collect();
    assert_eq!(unique.len(), paths.len());
}

#[test]
fn v2_tree_with_many_lossy_colliding_keys_parses_in_linear_time() {
    let count = 10_000usize;
    let tree: Vec<(Vec<u8>, Value)> = (0..count)
        .map(|i| {
            let key = vec![
                0x80 + ((i >> 12) & 63) as u8,
                0x80 + ((i >> 6) & 63) as u8,
                0x80 + (i & 63) as u8,
            ];
            (key, v2_leaf(1))
        })
        .collect();
    let info = Value::Dict(vec![
        (b"file tree".to_vec(), Value::Dict(tree)),
        (b"meta version".to_vec(), Value::Int(2)),
        (b"name".to_vec(), Value::Bytes(b"root".to_vec())),
        (b"piece length".to_vec(), Value::Int(16384)),
    ]);
    let started = std::time::Instant::now();
    let v2 = parse_v2(&info).unwrap().info;
    assert!(started.elapsed() < std::time::Duration::from_secs(5));
    let unique: HashSet<String> = v2.files.iter().map(|f| f.path.join("/")).collect();
    assert_eq!(unique.len(), count);
}

#[test]
fn names_longer_than_the_file_system_takes_are_cut_and_stay_apart() {
    let long = format!("{}.mkv", "a".repeat(300));
    let cut = fs_component(&long);
    assert_eq!(cut.len(), 255);
    assert!(cut.ends_with(".mkv"));

    let other = format!("{}x.mkv", "a".repeat(299));
    let mut paths = vec![vec![long], vec![other]];
    dedupe_paths(&mut paths, &[]);
    let second = fs_component(&paths[1][0]);
    assert_eq!(second.len(), 255);
    assert!(second.ends_with(" (1).mkv"), "{second}");

    let wide = "\u{6f22}".repeat(90);
    let fits = cfg!(any(windows, target_vendor = "apple"));
    assert_eq!(fs_component(&wide) == wide, fits);
}
