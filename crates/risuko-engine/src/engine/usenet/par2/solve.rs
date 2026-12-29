use std::fs;
use std::io::{Read, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};

use super::scan::read_block;
use super::set::{RecoverySet, SourceFile};
use super::write::Stage;
use super::{gf, limit, memory_limit, parallel, worker_count, Par2Error, Watch};

const BATCH_BLOCKS: u64 = 24;
const MIN_TILE_BYTES: usize = 16 * 1024;
const MAX_TILE_BYTES: usize = 256 * 1024;

pub(super) struct Repair {
    // Numbers of the blocks to rebuild, counted across the files of the set
    missing: Vec<usize>,
    batch: usize,
}

impl Repair {
    pub(super) fn new(missing: Vec<usize>, slice_size: u64) -> Result<Self, Par2Error> {
        let rows = missing.len() as u64;
        // Recovery rows, rebuilt rows and the decode matrix live for the whole repair
        let fixed = slice_size
            .saturating_mul(rows * 2)
            .saturating_add(rows * rows * 8);
        let batch = (memory_limit().saturating_sub(fixed) / slice_size).min(BATCH_BLOCKS);
        if batch == 0 {
            return Err(limit(
                "PAR2 repair would exceed the in-process memory limit",
            ));
        }
        Ok(Self {
            missing,
            batch: batch as usize,
        })
    }

    // Writes the rebuilt blocks into the staged copies of the files
    pub(super) fn run(
        &self,
        set: &RecoverySet,
        parity_files: &[PathBuf],
        stage: &Stage,
        watch: &Watch,
    ) -> Result<(), Par2Error> {
        let slice_size = set.slice_size as usize;
        let blocks = Blocks::new(set);
        let constants = rust_par2::matrix::par2_input_constants(blocks.0.len());
        let exponents: Vec<u32> = (set.recovery.keys().copied())
            .take(self.missing.len())
            .collect();
        let matrix = exponents
            .iter()
            .map(|&exponent| {
                (self.missing.iter())
                    .map(|&block| rust_par2::gf::pow(constants[block], exponent))
                    .collect()
            })
            .collect();
        let inverse = invert(matrix, watch)?;

        let mut rows = Vec::with_capacity(exponents.len());
        for exponent in &exponents {
            watch.check()?;
            let slice = set.recovery[exponent];
            let mut file = fs::File::open(&parity_files[slice.parity_file])?;
            file.seek(SeekFrom::Start(slice.offset))?;
            let mut row = vec![0u8; slice_size];
            file.read_exact(&mut row)?;
            rows.push(row);
        }
        self.subtract_known(&mut rows, &blocks, &constants, &exponents, watch)?;

        let mut rebuilt = vec![vec![0u8; slice_size]; rows.len()];
        let rows: Vec<&[u8]> = rows.iter().map(Vec::as_slice).collect();
        accumulate(&mut rebuilt, &rows, &inverse, watch)?;
        for (&number, data) in self.missing.iter().zip(&rebuilt) {
            watch.check()?;
            let (file, offset) = blocks.0[number];
            let len = (file.size - offset).min(set.slice_size) as usize;
            let mut target = fs::OpenOptions::new().write(true).open(stage.path(file))?;
            target.seek(SeekFrom::Start(offset))?;
            target.write_all(&data[..len])?;
        }
        Ok(())
    }

    // Takes the share of every block that is still there out of the recovery rows
    fn subtract_known(
        &self,
        rows: &mut [Vec<u8>],
        blocks: &Blocks,
        constants: &[u16],
        exponents: &[u32],
        watch: &Watch,
    ) -> Result<(), Par2Error> {
        let Some(slice_size) = rows.first().map(Vec::len) else {
            return Ok(());
        };
        let known: Vec<usize> = (0..blocks.0.len())
            .filter(|block| self.missing.binary_search(block).is_err())
            .collect();
        let mut buffers = vec![vec![0u8; slice_size]; self.batch.min(known.len())];
        // One at a time, a set can have more files than a process may hold open
        let mut open: Option<(&Path, fs::File)> = None;
        for batch in known.chunks(self.batch) {
            for (&number, buffer) in batch.iter().zip(&mut buffers) {
                let (file, offset) = blocks.0[number];
                let path = file.input.source_path.as_path();
                let mut source = match open.take() {
                    Some((current, source)) if current == path => source,
                    _ => fs::File::open(path)?,
                };
                source.seek(SeekFrom::Start(offset))?;
                read_block(&mut source, buffer, watch)?;
                open = Some((path, source));
            }
            let coefficients: Vec<Vec<u16>> = exponents
                .iter()
                .map(|&exponent| {
                    (batch.iter())
                        .map(|&block| rust_par2::gf::pow(constants[block], exponent))
                        .collect()
                })
                .collect();
            let sources: Vec<&[u8]> = buffers[..batch.len()].iter().map(Vec::as_slice).collect();
            accumulate(rows, &sources, &coefficients, watch)?;
        }
        Ok(())
    }
}

// Every block of the set in the order that numbers them, with its offset in its file
struct Blocks<'s, 'a>(Vec<(&'s SourceFile<'a>, u64)>);

impl<'s, 'a> Blocks<'s, 'a> {
    fn new(set: &'s RecoverySet<'a>) -> Self {
        let blocks = set.files.iter().flat_map(|file| {
            (0..file.slices.len() as u64).map(move |block| (file, block * set.slice_size))
        });
        Self(blocks.collect())
    }
}

// Gauss-Jordan over GF(2^16), with each row and its share of the result side by side in bytes
pub(super) fn invert(matrix: Vec<Vec<u16>>, watch: &Watch) -> Result<Vec<Vec<u16>>, Par2Error> {
    let size = matrix.len();
    let row_bytes = (size * 4).next_multiple_of(32);
    let mut augmented: Vec<Vec<u8>> = (matrix.iter().enumerate())
        .map(|(row, values)| {
            let mut bytes = vec![0u8; row_bytes];
            let (cells, _) = bytes.as_chunks_mut::<2>();
            for (cell, value) in cells.iter_mut().zip(values) {
                *cell = value.to_le_bytes();
            }
            cells[size + row] = 1u16.to_le_bytes();
            bytes
        })
        .collect();
    let cell =
        |row: &[u8], column: usize| u16::from_le_bytes([row[column * 2], row[column * 2 + 1]]);
    for column in 0..size {
        watch.check()?;
        let pivot = (column..size)
            .find(|&row| cell(&augmented[row], column) != 0)
            .ok_or_else(|| Par2Error::Repair("Decode matrix is singular".into()))?;
        augmented.swap(column, pivot);
        let mut pivot_row = std::mem::take(&mut augmented[column]);
        let inverse = rust_par2::gf::inv(cell(&pivot_row, column));
        for value in pivot_row.as_chunks_mut::<2>().0 {
            *value = rust_par2::gf::mul(u16::from_le_bytes(*value), inverse).to_le_bytes();
        }
        // The pivot's own place is empty while it is taken out
        for values in augmented.iter_mut().filter(|values| !values.is_empty()) {
            let factor = cell(values, column);
            if factor != 0 {
                gf::mul_add(values, &pivot_row, factor);
            }
        }
        augmented[column] = pivot_row;
    }
    Ok((augmented.iter())
        .map(|row| (size..size * 2).map(|column| cell(row, column)).collect())
        .collect())
}

// rows[r] += coefficients[r][s] * sources[s], cut into tiles that stay in the cache
pub(super) fn accumulate(
    rows: &mut [Vec<u8>],
    sources: &[&[u8]],
    coefficients: &[Vec<u16>],
    watch: &Watch,
) -> Result<(), Par2Error> {
    let slice_size = rows.first().map_or(0, Vec::len);
    if slice_size == 0 {
        return Ok(());
    }
    let workers = worker_count(usize::MAX);
    let tile_bytes = slice_size
        .div_ceil(workers)
        .clamp(MIN_TILE_BYTES, MAX_TILE_BYTES)
        .next_multiple_of(2);
    let mut tiles: Vec<(usize, Vec<&mut [u8]>)> = (0..slice_size.div_ceil(tile_bytes))
        .map(|tile| (tile * tile_bytes, Vec::with_capacity(rows.len())))
        .collect();
    for row in rows {
        for (tile, chunk) in tiles.iter_mut().zip(row.chunks_mut(tile_bytes)) {
            tile.1.push(chunk);
        }
    }
    let workers = workers.min(tiles.len());
    parallel(tiles, workers, |(offset, chunks)| {
        for (chunk, coefficients) in chunks.into_iter().zip(coefficients) {
            for (source, &coefficient) in sources.iter().zip(coefficients) {
                watch.check()?;
                gf::mul_add(chunk, &source[offset..offset + chunk.len()], coefficient);
            }
        }
        Ok(())
    })?;
    Ok(())
}
