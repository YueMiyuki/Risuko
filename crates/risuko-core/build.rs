use std::collections::{BTreeMap, BTreeSet};
use std::env;
use std::fs;
use std::io::Write;
use std::path::{Path, PathBuf};

use flate2::write::ZlibEncoder;
use flate2::Compression;
use serde_json::Value;

const MISSING_VALUE: &str = "\u{1}";

fn flatten_value(area: &str, prefix: &str, value: &Value, out: &mut BTreeMap<String, String>) {
    match value {
        Value::Object(map) => {
            for (k, v) in map {
                let next = if prefix.is_empty() {
                    k.clone()
                } else {
                    format!("{prefix}.{k}")
                };
                flatten_value(area, &next, v, out);
            }
        }
        Value::String(s) => {
            out.insert(format!("{area}.{prefix}"), s.clone());
        }
        _ => {}
    }
}

fn read_locale_dir(dir: &Path) -> BTreeMap<String, String> {
    let mut entries = BTreeMap::new();
    let mut files: Vec<PathBuf> = fs::read_dir(dir)
        .expect("read locale dir")
        .filter_map(|e| e.ok().map(|e| e.path()))
        .filter(|p| p.extension().and_then(|e| e.to_str()) == Some("json"))
        .collect();
    files.sort();
    for file in files {
        println!("cargo:rerun-if-changed={}", file.display());
        let area = file
            .file_stem()
            .and_then(|s| s.to_str())
            .expect("locale area stem");
        let raw = fs::read_to_string(&file).expect("read locale json");
        let parsed: Value = serde_json::from_str(&raw).expect("parse locale json");
        flatten_value(area, "", &parsed, &mut entries);
    }
    entries
}

fn main() {
    let manifest_dir = PathBuf::from(env::var("CARGO_MANIFEST_DIR").expect("CARGO_MANIFEST_DIR"));
    let locales_root = manifest_dir
        .join("..")
        .join("..")
        .join("src")
        .join("shared")
        .join("locales");
    println!("cargo:rerun-if-changed={}", locales_root.display());

    let mut tags: Vec<String> = fs::read_dir(&locales_root)
        .expect("read locales root")
        .filter_map(|e| e.ok())
        .filter(|e| e.file_type().map(|t| t.is_dir()).unwrap_or(false))
        .filter_map(|e| e.file_name().into_string().ok())
        .collect();
    tags.sort();

    let out_dir = PathBuf::from(env::var("OUT_DIR").expect("OUT_DIR"));
    let dest = out_dir.join("locales_gen.rs");
    let mut out = fs::File::create(&dest).expect("create locales_gen.rs");

    let compression = if env::var("PROFILE").as_deref() == Ok("debug") {
        Compression::fast()
    } else {
        Compression::best()
    };
    let compress = |parts: &[&str], name: &str| {
        assert!(
            parts.iter().all(|part| !part.contains('\0')),
            "NUL in {name}"
        );
        let mut encoder = ZlibEncoder::new(Vec::new(), compression);
        encoder
            .write_all(parts.join("\0").as_bytes())
            .expect("compress locale");
        let compressed = encoder.finish().expect("finish locale compression");
        fs::write(out_dir.join(name), compressed).expect("write compressed locale");
    };
    let maps: Vec<BTreeMap<String, String>> = tags
        .iter()
        .map(|tag| {
            let dir = locales_root.join(tag);
            println!("cargo:rerun-if-changed={}", dir.display());
            read_locale_dir(&dir)
        })
        .collect();
    let keys: BTreeSet<&str> = maps
        .iter()
        .flat_map(|map| map.keys().map(String::as_str))
        .collect();
    let keys: Vec<&str> = keys.into_iter().collect();
    compress(&keys, "locale_keys.bin");
    writeln!(out, "const MISSING_VALUE: &str = {MISSING_VALUE:?};").unwrap();
    writeln!(
        out,
        "const LOCALE_KEYS: &[u8] = include_bytes!(concat!(env!(\"OUT_DIR\"), \"/locale_keys.bin\"));"
    )
    .unwrap();
    writeln!(out, "pub const LOCALE_BLOBS: &[(&str, &[u8])] = &[").unwrap();
    for (idx, (tag, map)) in tags.iter().zip(&maps).enumerate() {
        let values: Vec<&str> = keys
            .iter()
            .map(|&key| match map.get(key) {
                Some(value) => {
                    assert!(value != MISSING_VALUE, "reserved value at {tag} {key}");
                    value.as_str()
                }
                None => MISSING_VALUE,
            })
            .collect();
        let bin_name = format!("locale_{idx}.bin");
        compress(&values, &bin_name);
        writeln!(
            out,
            "    ({tag:?}, include_bytes!(concat!(env!(\"OUT_DIR\"), \"/{bin_name}\"))),"
        )
        .unwrap();
    }
    writeln!(out, "];").unwrap();
}
