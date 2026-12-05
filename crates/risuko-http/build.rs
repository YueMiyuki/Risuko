use std::env;
use std::fs;
use std::io::Write;
use std::path::PathBuf;

use flate2::write::ZlibEncoder;
use flate2::Compression;

fn main() {
    let manifest_dir = PathBuf::from(env::var("CARGO_MANIFEST_DIR").expect("CARGO_MANIFEST_DIR"));
    let psl_path = manifest_dir.join("data").join("public_suffix_list.dat");
    println!("cargo:rerun-if-changed={}", psl_path.display());

    let raw = fs::read_to_string(&psl_path).expect("read public_suffix_list.dat");
    let mut compact = String::with_capacity(raw.len() / 2);
    for line in raw.lines() {
        let trimmed = line.trim();
        if trimmed.is_empty() || trimmed.starts_with("//") {
            continue;
        }
        compact.push_str(trimmed);
        compact.push('\n');
    }
    let compression = if env::var("PROFILE").as_deref() == Ok("debug") {
        Compression::fast()
    } else {
        Compression::best()
    };
    let mut encoder = ZlibEncoder::new(Vec::new(), compression);
    encoder.write_all(compact.as_bytes()).expect("compress psl");
    let compressed = encoder.finish().expect("finish psl compression");

    let out_dir = PathBuf::from(env::var("OUT_DIR").expect("OUT_DIR"));
    fs::write(out_dir.join("psl.bin"), compressed).expect("write psl.bin");
}
