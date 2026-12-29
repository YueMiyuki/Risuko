use std::collections::BTreeMap;

use percent_encoding::utf8_percent_encode;

use super::super::bencode::{encode_to_vec, Value};
use super::super::core::hash::{sha1, sha256, Id20, Id32};
use super::super::core::merkle::{piece_layer_root, BLOCK_SIZE};
use super::super::core::metainfo::MetaVersion;
use super::super::tracker::http::QUERY_SAFE;
use super::collect::SourceFile;
use super::hash::{FileHashes, Hashes};
use super::{padding_after, CreateOptions, Plan};

pub(super) struct Encoded {
    pub(super) bytes: Vec<u8>,
    pub(super) info_hash_v1: Option<Id20>,
    pub(super) info_hash_v2: Option<Id32>,
    pub(super) magnet: String,
}

type PieceLayers = BTreeMap<Vec<u8>, Value>;

pub(super) fn torrent(plan: &Plan, opts: &CreateOptions, hashes: Hashes) -> Encoded {
    let mut info = vec![
        entry("name", bytes(&plan.name)),
        entry("piece length", Value::Int(plan.piece_length.into())),
    ];
    if opts.private {
        info.push(entry("private", Value::Int(1)));
    }
    if let Some(source) = non_empty(&opts.source) {
        info.push(entry("source", bytes(source)));
    }
    if opts.version.has_v1() {
        info.push(entry("pieces", Value::Bytes(hashes.v1_pieces)));
        match plan.files.as_slice() {
            [only] if plan.single => {
                info.push(entry("length", Value::Int(only.length as i64)));
                if only.executable {
                    info.push(entry("attr", bytes("x")));
                }
            }
            _ => info.push(entry("files", v1_files(plan, opts.version))),
        }
    }
    let mut piece_layers = PieceLayers::new();
    if opts.version.has_v2() {
        info.push(entry("meta version", Value::Int(2)));
        info.push(entry(
            "file tree",
            file_tree(plan, &hashes.files, &mut piece_layers),
        ));
    }
    let info = Value::Dict(info);
    let info_bytes = encode_to_vec(&info);
    let info_hash_v1 = opts.version.has_v1().then(|| sha1(&info_bytes));
    let info_hash_v2 = opts.version.has_v2().then(|| sha256(&info_bytes));

    let trackers: Vec<Vec<String>> = opts
        .trackers
        .iter()
        .map(|tier| trimmed(tier))
        .filter(|tier| !tier.is_empty())
        .collect();
    let web_seeds = trimmed(&opts.web_seeds);
    let magnet = magnet_link(
        info_hash_v1,
        info_hash_v2,
        &plan.name,
        trackers.iter().flatten(),
        &web_seeds,
    );
    Encoded {
        bytes: top_level(info, opts, &trackers, &web_seeds, piece_layers),
        info_hash_v1,
        info_hash_v2,
        magnet,
    }
}

fn top_level(
    info: Value,
    opts: &CreateOptions,
    trackers: &[Vec<String>],
    web_seeds: &[String],
    piece_layers: PieceLayers,
) -> Vec<u8> {
    let list = |items: &[String]| Value::List(items.iter().map(bytes).collect());
    let mut top = vec![entry("info", info)];
    if let Some(first) = trackers.first().and_then(|tier| tier.first()) {
        top.push(entry("announce", bytes(first)));
    }
    if trackers.iter().map(Vec::len).sum::<usize>() > 1 {
        let tiers = trackers.iter().map(|tier| list(tier)).collect();
        top.push(entry("announce-list", Value::List(tiers)));
    }
    if !web_seeds.is_empty() {
        top.push(entry("url-list", list(web_seeds)));
    }
    if let Some(comment) = non_empty(&opts.comment) {
        top.push(entry("comment", bytes(comment)));
    }
    if let Some(created_by) = non_empty(&opts.created_by) {
        top.push(entry("created by", bytes(created_by)));
    }
    if let Some(date) = opts.creation_date {
        top.push(entry("creation date", Value::Int(date)));
    }
    if !piece_layers.is_empty() {
        top.push(entry(
            "piece layers",
            Value::Dict(piece_layers.into_iter().collect()),
        ));
    }
    encode_to_vec(&Value::Dict(top))
}

fn v1_files(plan: &Plan, version: MetaVersion) -> Value {
    let mut files = Vec::with_capacity(plan.files.len());
    for (index, file) in plan.files.iter().enumerate() {
        files.push(file_entry(file));
        let pad = padding_after(file.length, plan.piece_length);
        if version == MetaVersion::Hybrid && pad > 0 && index + 1 < plan.files.len() {
            files.push(padding_entry(pad));
        }
    }
    Value::List(files)
}

fn file_tree(plan: &Plan, hashes: &[FileHashes], piece_layers: &mut PieceLayers) -> Value {
    let mut tree = TreeDir::default();
    for (file, hashes) in plan.files.iter().zip(hashes) {
        // A file of one piece has its root over the blocks and no layer
        let pieces_root = match hashes.v2_roots.as_slice() {
            [] => None,
            [root] if file.length <= u64::from(plan.piece_length) => Some(*root),
            roots => {
                let root = piece_layer_root(roots, plan.piece_length / BLOCK_SIZE);
                piece_layers
                    .entry(root.0.to_vec())
                    .or_insert_with(|| Value::Bytes(roots.iter().flat_map(|h| h.0).collect()));
                Some(root)
            }
        };
        tree.insert(
            &plan.torrent_path(file),
            v2_file_entry(file.length, pieces_root, file.executable),
        );
    }
    tree.into_value()
}

#[derive(Default)]
struct TreeDir(BTreeMap<String, TreeNode>);

enum TreeNode {
    Dir(TreeDir),
    File(Value),
}

impl TreeDir {
    fn insert(&mut self, components: &[String], file: Value) {
        let Some((last, dirs)) = components.split_last() else {
            return;
        };
        let mut dir = self;
        for component in dirs {
            let node = dir
                .0
                .entry(component.clone())
                .or_insert_with(|| TreeNode::Dir(TreeDir::default()));
            dir = match node {
                TreeNode::Dir(child) => child,
                TreeNode::File(_) => return,
            };
        }
        dir.0.insert(last.clone(), TreeNode::File(file));
    }

    fn into_value(self) -> Value {
        Value::Dict(
            self.0
                .into_iter()
                .map(|(name, node)| {
                    let value = match node {
                        TreeNode::Dir(dir) => dir.into_value(),
                        TreeNode::File(file) => file,
                    };
                    (name.into_bytes(), value)
                })
                .collect(),
        )
    }
}

fn entry(key: &str, value: Value) -> (Vec<u8>, Value) {
    (key.as_bytes().to_vec(), value)
}

fn bytes(text: impl AsRef<str>) -> Value {
    Value::Bytes(text.as_ref().as_bytes().to_vec())
}

fn non_empty(value: &Option<String>) -> Option<&str> {
    value.as_deref().map(str::trim).filter(|v| !v.is_empty())
}

fn trimmed(values: &[String]) -> Vec<String> {
    values
        .iter()
        .filter_map(|v| Some(v.trim()).filter(|v| !v.is_empty()))
        .map(String::from)
        .collect()
}

fn file_entry(file: &SourceFile) -> Value {
    let mut fields = vec![
        entry("length", Value::Int(file.length as i64)),
        entry(
            "path",
            Value::List(file.components.iter().map(bytes).collect()),
        ),
    ];
    if file.executable {
        fields.push(entry("attr", bytes("x")));
    }
    Value::Dict(fields)
}

fn padding_entry(len: u64) -> Value {
    Value::Dict(vec![
        entry("attr", bytes("p")),
        entry("length", Value::Int(len as i64)),
        entry(
            "path",
            Value::List(vec![bytes(".pad"), bytes(len.to_string())]),
        ),
    ])
}

fn v2_file_entry(length: u64, pieces_root: Option<Id32>, executable: bool) -> Value {
    let mut fields = vec![entry("length", Value::Int(length as i64))];
    if let Some(root) = pieces_root {
        fields.push(entry("pieces root", Value::Bytes(root.0.to_vec())));
    }
    if executable {
        fields.push(entry("attr", bytes("x")));
    }
    Value::Dict(vec![(Vec::new(), Value::Dict(fields))])
}

fn magnet_link<'a>(
    v1: Option<Id20>,
    v2: Option<Id32>,
    name: &str,
    trackers: impl Iterator<Item = &'a String>,
    web_seeds: &[String],
) -> String {
    let mut parts = Vec::new();
    if let Some(v1) = v1 {
        parts.push(format!("xt=urn:btih:{}", v1.to_hex()));
    }
    if let Some(v2) = v2 {
        parts.push(format!("xt=urn:btmh:1220{}", v2.to_hex()));
    }
    parts.push(format!("dn={}", utf8_percent_encode(name, QUERY_SAFE)));
    for tracker in trackers {
        parts.push(format!("tr={}", utf8_percent_encode(tracker, QUERY_SAFE)));
    }
    for seed in web_seeds {
        parts.push(format!("ws={}", utf8_percent_encode(seed, QUERY_SAFE)));
    }
    format!("magnet:?{}", parts.join("&"))
}
