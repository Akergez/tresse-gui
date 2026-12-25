//! Local garbage collection: removes unreachable content objects under lock.

use tresse_lib::local_gc::collect_garbage;
use tresse_lib::operation::{OperationKind, Step, StepKind};

use crate::Repo;
use crate::cas::{load_merged_meta, open_local_store};

type Failure = Box<dyn std::error::Error>;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GcResult {
    pub removed_objects: usize,
}

pub fn run(repo: &Repo) -> Result<GcResult, Failure> {
    match repo.vault().metadata(".tresse")? {
        Some(meta) if meta.is_dir => {}
        _ => return Err("not a tresse repository; run `tresse init` first".into()),
    }

    let mut operation =
        crate::operation::begin_carrying(repo, OperationKind::Gc, [Step::new(StepKind::Gc)])?;
    operation.start(StepKind::Gc)?;
    let mut local = open_local_store(repo)?;
    let meta = load_merged_meta(&local)?;
    let plan = collect_garbage(&meta, &mut local)?;
    operation.finish(StepKind::Gc)?;
    operation.complete_or_leave()?;

    Ok(GcResult {
        removed_objects: plan.remove.len(),
    })
}
