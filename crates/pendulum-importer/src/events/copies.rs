//! Collect sparse backing tiles and coverage for the same edits emitted to
//! the event script. Branches share the audit but fork the known plane state.
use super::phase::{LeafStmt, Stmt};
use crate::events_ops::DecompileCtx;
use crate::tile_copy::{MapTileCopyReqs, TileCopyImportAudit, TileCopySyncState};

pub(crate) struct TileCopySink<'a> {
    reqs: &'a mut MapTileCopyReqs,
    pub(crate) audit: &'a mut TileCopyImportAudit,
    pub(crate) synced: TileCopySyncState,
}

impl<'a> TileCopySink<'a> {
    pub(crate) fn new(reqs: &'a mut MapTileCopyReqs, audit: &'a mut TileCopyImportAudit) -> Self {
        Self {
            reqs,
            audit,
            synced: TileCopySyncState::default(),
        }
    }

    pub(crate) fn branch(&mut self) -> TileCopySink<'_> {
        TileCopySink {
            reqs: self.reqs,
            audit: self.audit,
            synced: self.synced.clone(),
        }
    }

    pub(crate) fn emit(
        &mut self,
        ctx: &DecompileCtx<'_>,
        pos: usize,
        len: usize,
        end: usize,
        out: &mut Vec<Stmt>,
    ) -> usize {
        match self
            .synced
            .project(&ctx.ev[pos..end], ctx.has_l3, ctx.shape_proof)
        {
            Ok((copy, count)) => {
                self.reqs.record(copy.src_rect(), copy.mask);
                self.audit.record_emitted(copy);
                out.push(Stmt::Leaf(LeafStmt::copy_tiles(copy.format_stmt(""))));
                count * len
            }
            Err(reason) => {
                self.audit.record_skipped(reason);
                len
            }
        }
    }
}
