use std::collections::BTreeSet;
use std::path::PathBuf;

use super::scan::{self, Check, VerifyMemo};
use super::set::{RecoverySet, SourceFile};
use super::solve::Repair;
use super::write::{self, Stage};
use super::{limit, parallel, Par2Error, Par2RepairRequest, Watch};

const MAX_REPAIR_BLOCKS: u32 = 1_024;

pub(super) struct Plan<'a> {
    set: RecoverySet<'a>,
    checks: Vec<Check>,
    repair: Option<Repair>,
}

impl<'a> Plan<'a> {
    pub(super) fn assess(
        set: RecoverySet<'a>,
        incomplete: &BTreeSet<String>,
        memo: &VerifyMemo,
        watch: &Watch,
    ) -> Result<Self, Par2Error> {
        let checks = scan::check_set(&set, incomplete, memo, watch)?;
        let mut missing = Vec::new();
        let mut first_block = 0;
        for (file, check) in set.files.iter().zip(&checks) {
            if let Check::Damaged(bad) = check {
                missing.extend(bad.iter().map(|&block| first_block + block as usize));
            }
            first_block += file.slices.len();
        }
        let needed = missing.len() as u32;
        let available = set.recovery.len() as u32;
        if needed > MAX_REPAIR_BLOCKS {
            return Err(limit(
                "PAR2 recovery set has too many blocks for in-process repair",
            ));
        }
        if needed > available {
            return Err(Par2Error::InsufficientRecovery { needed, available });
        }
        let repair = match missing.is_empty() {
            true => None,
            false => Some(Repair::new(missing, set.slice_size)?),
        };
        Ok(Self {
            set,
            checks,
            repair,
        })
    }

    // Returns the files that are now at their final path
    pub(super) fn apply(
        self,
        request: &Par2RepairRequest,
        watch: &Watch,
    ) -> Result<Vec<PathBuf>, Par2Error> {
        watch.check()?;
        let mut changed = Vec::new();
        let mut moved = Vec::new();
        let mut in_place = Vec::new();
        for (file, check) in self.set.files.iter().zip(&self.checks) {
            if *check != Check::Intact {
                changed.push(file);
            } else if file.input.source_path != file.input.output_path {
                moved.push(file);
            } else {
                in_place.push(file);
            }
        }
        // Files that were already in place count as outputs only when nothing was rebuilt
        let mut outputs = Vec::new();
        if changed.is_empty() {
            outputs.extend(in_place.iter().map(|file| file.input.output_path.clone()));
        }
        if !changed.is_empty() || !moved.is_empty() {
            let stage = self.stage(request, &changed, &moved, watch)?;
            let mut staged: Vec<&SourceFile> = changed.into_iter().chain(moved).collect();
            staged.sort_by_key(|file| file.name());
            outputs.extend(write::promote(&stage, &staged, watch)?);
        }
        outputs.sort();
        Ok(outputs)
    }

    fn stage(
        &self,
        request: &Par2RepairRequest,
        changed: &[&SourceFile],
        moved: &[&SourceFile],
        watch: &Watch,
    ) -> Result<Stage, Par2Error> {
        let stage = Stage::create(&request.destination)?;
        let sizes = |files: &[&SourceFile]| files.iter().map(|file| file.size).sum::<u64>();
        stage.ensure_space(
            sizes(changed),
            sizes(moved),
            request.limits.free_space_reserve_bytes,
        )?;
        for file in moved {
            let path = stage.path(file);
            if stage.link_or_copy(&file.input.source_path, &path, watch)? {
                verify(file, path, watch, "of the staged copy")?;
            }
        }
        for file in changed {
            write::sparse_copy(&file.input.source_path, &stage.path(file), watch)?;
        }
        if let Some(repair) = &self.repair {
            repair.run(&self.set, &request.parity_files, &stage, watch)?;
        }
        for file in changed {
            write::set_len(&stage.path(file), file.size)?;
        }
        let workers = scan::workers(self.set.slice_size, changed.len())?;
        parallel(changed.to_vec(), workers, |file| {
            verify(file, stage.path(file), watch, "after repair")
        })?;
        Ok(stage)
    }
}

fn verify(file: &SourceFile, path: PathBuf, watch: &Watch, when: &str) -> Result<(), Par2Error> {
    if scan::md5_file(&path, watch)? != file.md5 {
        return Err(Par2Error::Repair(format!(
            "Verification {when} failed for {}",
            file.name()
        )));
    }
    Ok(())
}
