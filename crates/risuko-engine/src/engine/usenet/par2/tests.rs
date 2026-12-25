use super::*;
use crate::engine::error_code::{classify_error, ErrorCode};
use md5::{Digest, Md5};
use std::io::Write;

const SLICE: usize = 4;
const SET: [u8; 16] = [0x5a; 16];

fn packet(set_id: [u8; 16], packet_type: &[u8; 16], body: &[u8]) -> Vec<u8> {
    let data = [&set_id[..], packet_type, body].concat();
    let mut packet = b"PAR2\0PKT".to_vec();
    packet.extend_from_slice(&((32 + data.len()) as u64).to_le_bytes());
    packet.extend_from_slice(&Md5::digest(&data));
    packet.extend_from_slice(&data);
    packet
}

fn md5(bytes: &[u8]) -> [u8; 16] {
    Md5::digest(bytes).into()
}

fn padded(chunk: &[u8], slice: usize) -> Vec<u8> {
    let mut block = chunk.to_vec();
    block.resize(slice, 0);
    block
}

fn index_packets(set_id: [u8; 16], slice: usize, files: &[([u8; 16], &str, &[u8])]) -> Vec<u8> {
    let mut main = (slice as u64).to_le_bytes().to_vec();
    main.extend_from_slice(&(files.len() as u32).to_le_bytes());
    for (file_id, _, _) in files {
        main.extend_from_slice(file_id);
    }
    let mut index = packet(set_id, b"PAR 2.0\0Main\0\0\0\0", &main);
    for (file_id, name, data) in files {
        let mut description = [
            &file_id[..],
            &md5(data),
            &md5(&data[..data.len().min(16_384)]),
            &(data.len() as u64).to_le_bytes(),
            name.as_bytes(),
        ]
        .concat();
        description.resize((description.len() + 1).next_multiple_of(4), 0);
        index.extend(packet(set_id, b"PAR 2.0\0FileDesc", &description));

        let mut checksums = file_id.to_vec();
        for chunk in data.chunks(slice) {
            let block = padded(chunk, slice);
            checksums.extend_from_slice(&md5(&block));
            checksums.extend_from_slice(&crc32fast::hash(&block).to_le_bytes());
        }
        index.extend(packet(set_id, b"PAR 2.0\0IFSC\0\0\0\0", &checksums));
    }
    index
}

fn recovery_packet(set_id: [u8; 16], exponent: u32, data: &[u8]) -> Vec<u8> {
    let body = [&exponent.to_le_bytes()[..], data].concat();
    packet(set_id, b"PAR 2.0\0RecvSlic", &body)
}

fn recovery_packets(set_id: [u8; 16], slice: usize, data: &[&[u8]], count: u32) -> Vec<u8> {
    let blocks: Vec<Vec<u8>> = (data.iter())
        .flat_map(|data| data.chunks(slice))
        .map(|chunk| padded(chunk, slice))
        .collect();
    let constants = rust_par2::matrix::par2_input_constants(blocks.len());
    (0..count)
        .flat_map(|exponent| {
            let mut recovery = vec![0u8; slice];
            for (block, &constant) in blocks.iter().zip(&constants) {
                let coefficient = rust_par2::gf::pow(constant, exponent);
                rust_par2::gf_simd_public::mul_add_buffer(&mut recovery, block, coefficient);
            }
            recovery_packet(set_id, exponent, &recovery)
        })
        .collect()
}

pub(crate) fn write_fixture(
    parity_dir: &Path,
    name: &str,
    data: &[u8],
    recovery: bool,
) -> Vec<PathBuf> {
    write_set_fixture(parity_dir, SET, [0x11; 16], name, "sample", data, recovery)
}

pub(crate) fn write_set_fixture(
    parity_dir: &Path,
    set_id: [u8; 16],
    file_id: [u8; 16],
    name: &str,
    parity_base: &str,
    data: &[u8],
    recovery: bool,
) -> Vec<PathBuf> {
    let index = index_packets(set_id, SLICE, &[(file_id, name, data)]);
    let index_path = parity_dir.join(format!("{parity_base}.par2"));
    fs::write(&index_path, &index).unwrap();
    if !recovery {
        return vec![index_path];
    }
    let volume = [index, recovery_packets(set_id, SLICE, &[data], 1)].concat();
    let volume_path = parity_dir.join(format!("{parity_base}.vol00+1.par2"));
    fs::write(&volume_path, volume).unwrap();
    vec![index_path, volume_path]
}

struct Case {
    dir: tempfile::TempDir,
    parity: tempfile::TempDir,
    request: Par2RepairRequest,
}

impl Case {
    // Every file starts as a partial download of 8 bytes that has to be covered
    fn new(names: &[&str]) -> Self {
        let dir = tempfile::tempdir().unwrap();
        let mut limits = ArchiveLimits::platform_defaults();
        limits.free_space_reserve_bytes = 0;
        let data_files = names
            .iter()
            .map(|name| Par2InputFile {
                manifest_name: name.to_string(),
                source_path: dir.path().join(format!("{name}.part")),
                output_path: dir.path().join(name),
                expected_size: Some(8),
                listed_bytes: u64::MAX,
            })
            .collect();
        let request = Par2RepairRequest {
            destination: dir.path().to_path_buf(),
            data_files,
            parity_files: Vec::new(),
            required_incomplete_names: names.iter().map(|name| name.to_string()).collect(),
            limits,
            active_started_at: None,
            active_elapsed_before_repair: None,
        };
        Self {
            dir,
            parity: tempfile::tempdir().unwrap(),
            request,
        }
    }

    fn one(data: &[u8], recovery: bool) -> Self {
        let mut case = Self::new(&["data.bin"]);
        case.request.parity_files = write_fixture(case.parity.path(), "data.bin", data, recovery);
        case
    }

    // a.bin and b.bin, each with its own recovery set
    fn two_sets(a_recovery: bool) -> Self {
        let mut case = Self::new(&["a.bin", "b.bin"]);
        for (id, name, data, recovery) in [
            (1, "a.bin", b"ABCDEFGH", a_recovery),
            (2, "b.bin", b"IJKLMNOP", true),
        ] {
            let base = &name[..1];
            let files = write_set_fixture(
                case.parity.path(),
                [id; 16],
                [id; 16],
                name,
                base,
                data,
                recovery,
            );
            case.request.parity_files.extend(files);
        }
        case
    }

    // One set over a.bin and b.bin
    fn shared_set(recovery_blocks: u32) -> Self {
        let mut case = Self::new(&["a.bin", "b.bin"]);
        let data: [&[u8]; 2] = [b"ABCDEFGH", b"IJKLMNOP"];
        let files = [([1; 16], "a.bin", data[0]), ([2; 16], "b.bin", data[1])];
        let mut bytes = index_packets(SET, SLICE, &files);
        bytes.extend(recovery_packets(SET, SLICE, &data, recovery_blocks));
        case.parity_file("shared.par2", &bytes);
        case
    }

    fn parity_file(&mut self, name: &str, bytes: &[u8]) {
        let path = self.parity.path().join(name);
        fs::write(&path, bytes).unwrap();
        self.request.parity_files.push(path);
    }

    fn part(&self, name: &str, bytes: &[u8]) {
        fs::write(self.dir.path().join(format!("{name}.part")), bytes).unwrap();
    }

    fn in_place(&mut self, index: usize, bytes: &[u8]) {
        let file = &mut self.request.data_files[index];
        file.source_path = file.output_path.clone();
        fs::write(&file.source_path, bytes).unwrap();
        self.request
            .required_incomplete_names
            .remove(&file.manifest_name);
    }

    fn run(&self) -> Result<Par2RepairResult, Par2Error> {
        verify_or_repair_with_cancel(&self.request, &VerifyMemo::default(), None)
    }

    fn output(&self, name: &str) -> PathBuf {
        self.dir.path().join(name)
    }

    fn read(&self, name: &str) -> Vec<u8> {
        fs::read(self.output(name)).unwrap()
    }

    fn entries(&self) -> Vec<String> {
        let mut names: Vec<String> = fs::read_dir(self.dir.path())
            .unwrap()
            .map(|entry| entry.unwrap().file_name().into_string().unwrap())
            .collect();
        names.sort();
        names
    }
}

#[test]
fn repairs_a_partial_file_and_keeps_the_part() {
    let case = Case::one(b"ABCDEFGH", true);
    case.part("data.bin", b"ABCD\0\0\0\0");

    let result = case.run().unwrap();

    assert_eq!(result.promoted_outputs, vec![case.output("data.bin")]);
    assert_eq!(case.read("data.bin"), b"ABCDEFGH");
    assert_eq!(case.read("data.bin.part"), b"ABCD\0\0\0\0");
    assert_eq!(case.entries(), ["data.bin", "data.bin.part"]);
}

#[test]
fn a_cut_off_file_keeps_its_good_blocks_and_is_replaced_in_place() {
    let mut case = Case::one(b"ABCDEFGH", true);
    case.in_place(0, b"ABCD");

    case.run().unwrap();

    assert_eq!(case.read("data.bin"), b"ABCDEFGH");
    assert_eq!(case.entries(), ["data.bin"]);
}

#[test]
fn repairs_large_blocks_in_several_files() {
    let slice = 64 * 1024 + 4;
    let data: Vec<Vec<u8>> = (0..2u32)
        .map(|file| {
            (0..slice * 30 - 7)
                .map(|at| {
                    (at as u32)
                        .wrapping_mul(2_654_435_761 + file * 2)
                        .to_le_bytes()[3]
                })
                .collect()
        })
        .collect();
    let mut case = Case::new(&["a.bin", "b.bin"]);
    let files = [
        ([1; 16], "a.bin", data[0].as_slice()),
        ([2; 16], "b.bin", data[1].as_slice()),
    ];
    let mut bytes = index_packets(SET, slice, &files);
    bytes.extend(recovery_packets(SET, slice, &[&data[0], &data[1]], 4));
    case.parity_file("large.par2", &bytes);
    for (input, data) in case.request.data_files.iter_mut().zip(&data) {
        input.expected_size = Some(data.len() as u64);
        let mut part = data.clone();
        part[slice * 3..slice * 4].fill(0);
        let end = part.len();
        part[end - 100..].fill(0);
        fs::write(&input.source_path, part).unwrap();
    }

    case.run().unwrap();

    assert!(case.read("a.bin") == data[0] && case.read("b.bin") == data[1]);
}

#[test]
fn complete_files_are_verified_where_they_are() {
    let mut case = Case::one(b"ABCDEFGH", true);
    case.in_place(0, b"ABCDEFGH");

    let result = case.run().unwrap();

    assert_eq!(result.promoted_outputs, vec![case.output("data.bin")]);
    assert_eq!(case.entries(), ["data.bin"]);
}

#[test]
fn a_set_that_declares_more_than_the_ratio_limit_allows_is_refused() {
    let mut case = Case::one(b"ABCDEFGH", true);
    case.in_place(0, b"ABCDEFGH");
    case.request.data_files[0].expected_size = None;
    case.request.data_files[0].listed_bytes = 1;

    case.request.limits.max_compression_ratio = 7;
    let error = case.run().unwrap_err().to_string();
    assert!(error.contains("ratio limit"), "{error}");
    assert_eq!(
        classify_error(&error, "usenet"),
        ErrorCode::USENET_ARCHIVE_LIMIT
    );

    case.request.limits.max_compression_ratio = 8;
    case.run().unwrap();
}

#[test]
fn too_little_recovery_changes_nothing() {
    let case = Case::one(b"ABCDEFGH", false);
    case.part("data.bin", b"ABCD\0\0\0\0");

    let error = case.run().unwrap_err();

    assert!(matches!(error, Par2Error::InsufficientRecovery { .. }));
    assert_eq!(case.entries(), ["data.bin.part"]);
}

#[test]
fn every_set_is_completed() {
    let case = Case::two_sets(true);
    case.part("a.bin", b"ABCD\0\0\0\0");
    case.part("b.bin", b"IJKLMNOP");

    case.run().unwrap();

    assert_eq!(case.read("a.bin"), b"ABCDEFGH");
    assert_eq!(case.read("b.bin"), b"IJKLMNOP");
}

#[test]
fn one_set_short_of_recovery_changes_nothing() {
    let mut case = Case::two_sets(false);
    case.request.parity_files.reverse();
    case.part("a.bin", b"ABCD\0\0\0\0");
    case.part("b.bin", b"IJKL\0\0\0\0");

    let error = case.run().unwrap_err();

    assert!(
        matches!(
            error,
            Par2Error::InsufficientRecovery {
                needed: 1,
                available: 0
            }
        ),
        "{error}"
    );
    assert_eq!(case.entries(), ["a.bin.part", "b.bin.part"]);
}

#[test]
fn a_file_no_set_covers_is_refused() {
    let mut case = Case::new(&["data.bin", "other.bin"]);
    case.request.parity_files = write_fixture(case.parity.path(), "data.bin", b"ABCDEFGH", true);
    case.part("data.bin", b"ABCD\0\0\0\0");
    case.part("other.bin", b"\0\0\0\0");

    let error = case.run().unwrap_err();

    assert!(error
        .to_string()
        .contains("covers incomplete files other.bin"));
    assert_eq!(case.entries(), ["data.bin.part", "other.bin.part"]);
}

#[test]
fn a_set_over_unknown_files_is_skipped_unless_something_needs_it() {
    let mut case = Case::new(&["a.bin", "b.bin", "c.bin"]);
    let sets: [[([u8; 16], &str, &[u8]); 2]; 2] = [
        [
            ([1; 16], "a.bin", b"ABCDEFGH"),
            ([4; 16], "unknown.bin", b"QRSTUVWX"),
        ],
        [
            ([2; 16], "b.bin", b"IJKLMNOP"),
            ([3; 16], "c.bin", b"YZ012345"),
        ],
    ];
    case.parity_file("a.par2", &index_packets([1; 16], SLICE, &sets[0]));
    case.parity_file("b.par2", &index_packets([2; 16], SLICE, &sets[1]));
    case.part("a.bin", b"ABCDEFGH");
    case.part("b.bin", b"IJKLMNOP");
    case.part("c.bin", b"YZ012345");

    let error = case.run().unwrap_err();
    assert!(error.to_string().contains("covers incomplete files a.bin"));
    assert!(!case.output("b.bin").exists());

    case.request.required_incomplete_names.clear();
    let result = case.run().unwrap();
    assert_eq!(
        result.promoted_outputs,
        vec![case.output("b.bin"), case.output("c.bin")]
    );
}

#[test]
fn only_rebuilt_and_moved_files_are_reported_after_a_repair() {
    let mut case = Case::shared_set(2);
    case.in_place(0, b"ABCDEFGH");
    case.part("b.bin", b"IJKL\0\0\0\0");

    let result = case.run().unwrap();

    assert_eq!(result.promoted_outputs, vec![case.output("b.bin")]);
    assert_eq!(case.read("b.bin"), b"IJKLMNOP");
}

#[test]
fn a_repair_also_moves_an_intact_partial_file() {
    let case = Case::shared_set(2);
    case.part("a.bin", b"ABCDEFGH");
    case.part("b.bin", b"\0\0\0\0\0\0\0\0");

    let result = case.run().unwrap();

    assert_eq!(result.promoted_outputs.len(), 2);
    assert_eq!(case.read("a.bin"), b"ABCDEFGH");
    assert_eq!(case.read("b.bin"), b"IJKLMNOP");
}

#[test]
fn a_damaged_packet_is_taken_from_another_volume() {
    let case = Case::one(b"ABCDEFGH", true);
    case.part("data.bin", b"ABCD\0\0\0\0");
    let index = &case.request.parity_files[0];
    let mut bytes = fs::read(index).unwrap();
    bytes[8] ^= 1;
    let last = bytes.len() - 1;
    bytes[last] ^= 1;
    fs::write(index, [&b"junk!"[..], &bytes].concat()).unwrap();

    case.run().unwrap();

    assert_eq!(case.read("data.bin"), b"ABCDEFGH");
}

#[test]
fn a_packet_that_lost_bytes_does_not_hide_the_next_one() {
    let mut case = Case::new(&["data.bin"]);
    case.part("data.bin", b"ABCD\0\0\0\0");
    let mut bytes = packet(SET, b"PAR 2.0\0FileDesc", &[0; 64]);
    bytes.truncate(bytes.len() - 8);
    bytes.extend(index_packets(
        SET,
        SLICE,
        &[([1; 16], "data.bin", b"ABCDEFGH")],
    ));
    bytes.extend(recovery_packets(SET, SLICE, &[b"ABCDEFGH"], 1));
    case.parity_file("cut.par2", &bytes);

    case.run().unwrap();

    assert_eq!(case.read("data.bin"), b"ABCDEFGH");
}

#[test]
fn a_long_name_can_be_replaced_in_place() {
    let name = "n".repeat(230);
    let mut case = Case::new(&[&name]);
    case.request.parity_files = write_fixture(case.parity.path(), &name, b"ABCDEFGH", true);
    case.in_place(0, b"ABCD");

    case.run().unwrap();

    assert_eq!(case.read(&name), b"ABCDEFGH");
}

#[test]
fn parity_without_the_needed_packets_is_malformed() {
    let good = Case::one(b"ABCDEFGH", false);
    let mut damaged = fs::read(&good.request.parity_files[0]).unwrap();
    let last = damaged.len() - 1;
    damaged[last] ^= 1;
    for bytes in [b"not a parity file".to_vec(), damaged] {
        let mut case = Case::new(&["data.bin"]);
        case.part("data.bin", b"ABCD\0\0\0\0");
        case.parity_file("bad.par2", &bytes);

        let error = case.run().unwrap_err();

        assert!(matches!(error, Par2Error::Malformed(_)), "{error}");
    }
}

#[test]
fn unsafe_names_are_refused() {
    let mut case = Case::new(&["data.bin"]);
    case.request.parity_files =
        write_fixture(case.parity.path(), "../escape.bin", b"ABCDEFGH", true);
    case.part("data.bin", b"ABCD\0\0\0\0");

    assert!(matches!(case.run(), Err(Par2Error::UnsafePath(_))));

    let collision = Case::new(&["Data.bin", "data.bin"]);
    collision.part("Data.bin", b"ABCD");
    collision.part("data.bin", b"ABCD");
    let error = Inputs::new(&collision.request.data_files, collision.request.limits);
    assert!(matches!(error, Err(Par2Error::UnusableNames(_))));
}

#[test]
fn the_limits_hold() {
    let mut case = Case::one(b"ABCDEFGH", true);
    case.part("data.bin", b"ABCD\0\0\0\0");

    case.request.limits.max_expanded_bytes = 100;
    let error = case.run().unwrap_err();
    assert!(error.to_string().contains("task-wide limit"), "{error}");
    case.request.limits = ArchiveLimits::platform_defaults();

    case.request.limits.free_space_reserve_bytes = u64::MAX / 2;
    let error = case.run().unwrap_err();
    assert!(error.to_string().contains("free space"), "{error}");
    assert_eq!(case.entries(), ["data.bin.part"]);
    case.request.limits.free_space_reserve_bytes = 0;

    case.request.active_elapsed_before_repair = Some(Duration::from_secs(
        case.request.limits.max_active_seconds + 1,
    ));
    let error = case.run().unwrap_err();
    assert!(error.to_string().contains("active-time"), "{error}");
    case.request.active_elapsed_before_repair = None;

    let excess: Vec<u8> = (0..=4096)
        .flat_map(|exponent| recovery_packet([7; 16], exponent, &[]))
        .collect();
    case.parity_file("excess.par2", &excess);
    assert!(matches!(case.run(), Err(Par2Error::Limits(_))));
    assert_eq!(case.entries(), ["data.bin.part"]);
}

#[test]
fn a_repair_of_too_many_blocks_is_refused() {
    let data = vec![1u8; SLICE * 1025];
    let mut case = Case::new(&["data.bin"]);
    case.request.data_files[0].expected_size = None;
    case.request.parity_files = write_fixture(case.parity.path(), "data.bin", &data, false);
    case.part("data.bin", b"");

    let error = case.run().unwrap_err();

    assert!(error.to_string().contains("too many blocks"), "{error}");
}

#[test]
fn large_blocks_get_fewer_threads_and_are_refused_only_when_one_does_not_fit() {
    assert_eq!(scan::workers(memory_limit() / 2, 8).unwrap(), 1);
    assert!(scan::workers(memory_limit(), 1).is_err());
}

#[test]
fn a_cancelled_repair_writes_nothing() {
    let case = Case::one(b"ABCDEFGH", true);
    case.part("data.bin", b"ABCD\0\0\0\0");
    let cancel = CancellationToken::new();
    cancel.cancel();

    let result = verify_or_repair_with_cancel(&case.request, &VerifyMemo::default(), Some(&cancel));

    assert!(matches!(result, Err(Par2Error::Cancelled)));
    assert_eq!(case.entries(), ["data.bin.part"]);
}

#[test]
fn an_unchanged_file_is_not_hashed_twice_in_one_task() {
    let mut case = Case::one(b"ABCDEFGH", false);
    case.in_place(0, b"ABCDEFGH");
    let path = case.output("data.bin");
    let memo = VerifyMemo::default();
    let run = || verify_or_repair_with_cancel(&case.request, &memo, None);
    run().unwrap();
    let modified = fs::metadata(&path).unwrap().modified().unwrap();
    let mut writer = fs::OpenOptions::new().write(true).open(&path).unwrap();

    writer.write_all(b"XXXX").unwrap();
    writer.set_modified(modified).unwrap();
    run().unwrap();

    writer
        .set_modified(modified + Duration::from_secs(10))
        .unwrap();
    assert!(run().is_err());
    assert_eq!(memo.take_promoted().len(), 2);
}

#[test]
fn the_decode_matrix_is_inverted() {
    use rand::{rngs::StdRng, RngExt, SeedableRng};
    let watch = Watch {
        cancel: None,
        started: Instant::now(),
        elapsed_before: Duration::ZERO,
        max_seconds: 60,
    };
    let mut rng = StdRng::seed_from_u64(1);
    for size in (1..=20).chain([64, 101]) {
        let mut matrix: Vec<Vec<u16>> = (0..size)
            .map(|_| (0..size).map(|_| rng.random()).collect())
            .collect();
        if size > 1 {
            matrix[0][0] = 0;
        }
        let inverse = solve::invert(matrix.clone(), &watch).unwrap();
        let columns = |at: usize| inverse.iter().map(move |values| values[at]);
        for (row, values) in matrix.iter().enumerate() {
            for column in 0..size {
                let product = (values.iter().zip(columns(column)))
                    .fold(0, |sum, (&a, b)| sum ^ rust_par2::gf::mul(a, b));
                assert_eq!(product, u16::from(row == column), "size {size}");
            }
        }
    }
    assert!(solve::invert(vec![vec![0; 3]; 3], &watch).is_err());
}
