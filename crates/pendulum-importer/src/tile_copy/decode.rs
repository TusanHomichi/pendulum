//! Project instructions only when each exported tile, including its bank
//! bit, can be represented exactly by the generic map edit operation.
use super::*;
use crate::events_mem::op_len;

/// Map-wide static proof of which 64x64 WRAM cells preserve their initial `p0 >> 2`
/// elevation shape (`$C0:9AE3`) across every `0xE4`/`0xE5` copy in one location's script.
///
/// When every cell in a copy's `src` and `dst` rectangles is invariant and shares the
/// exact same `p0 >> 2` shape, a `P2`-only (or `L1 + L1_BANK + P2`) copy preserves the
/// destination's collision shape and projects cleanly onto single-plane collision.
#[derive(Debug, Clone)]
pub(crate) struct StaticShapeProof {
    shapes: Vec<u8>,
    dirty: Vec<bool>,
}

impl StaticShapeProof {
    pub(crate) fn new(raw: &RawMap, ev: &[u8], fn_starts: &[usize]) -> Self {
        let dim = usize::from(SNES_WRAM_MAP_DIM);
        let grid_len = dim * dim;
        let mut shapes = vec![0u8; grid_len];
        let mut dirty = vec![true; grid_len];

        let valid_w = raw.l1_w.min(dim);
        let valid_h = raw.l1_h.min(dim);
        for y in 0..valid_h {
            for x in 0..valid_w {
                if let Some(&shape) = raw.metatile_shapes.get(y * raw.l1_w + x) {
                    let idx = y * dim + x;
                    shapes[idx] = shape;
                    dirty[idx] = false;
                }
            }
        }

        let mut p0_copies = Vec::new();
        for (i, &start) in fn_starts.iter().enumerate() {
            let end = fn_starts.get(i + 1).copied().unwrap_or(ev.len());
            let mut pos = start;
            while pos < end {
                let op = ev[pos];
                let ln = op_len(ev, pos, end).min(end - pos).max(1);
                if matches!(op, 0xE4 | 0xE5) {
                    if ln < 8 {
                        dirty.fill(true);
                        return Self { shapes, dirty };
                    }
                    let flags = ev[pos + 7];
                    if (flags & FLAG_P0_FULL) != 0 {
                        match parse_copy_tiles_geom(&ev[pos..pos + 8]) {
                            Ok(geom) => p0_copies.push(geom),
                            Err(_) => {
                                dirty.fill(true);
                                return Self { shapes, dirty };
                            }
                        }
                    }
                }
                pos += ln;
            }
        }

        // Fixed-point dirty propagation across all `FLAG_P0_FULL` copies in any order:
        // any cell whose shape can ever differ from its initial map value becomes dirty.
        loop {
            let mut changed = false;
            for &geom in &p0_copies {
                if !geom.is_disjoint() {
                    for dy in 0..usize::from(geom.height) {
                        let dst_row = (usize::from(geom.dst_y) + dy) * dim;
                        for dx in 0..usize::from(geom.width) {
                            let d = dst_row + usize::from(geom.dst_x) + dx;
                            if !dirty[d] {
                                dirty[d] = true;
                                changed = true;
                            }
                        }
                    }
                    continue;
                }
                for dy in 0..usize::from(geom.height) {
                    let src_row = (usize::from(geom.src_y) + dy) * dim;
                    let dst_row = (usize::from(geom.dst_y) + dy) * dim;
                    for dx in 0..usize::from(geom.width) {
                        let s = src_row + usize::from(geom.src_x) + dx;
                        let d = dst_row + usize::from(geom.dst_x) + dx;
                        if !dirty[d] && (dirty[s] || shapes[s] != shapes[d]) {
                            dirty[d] = true;
                            changed = true;
                        }
                    }
                }
            }
            if !changed {
                break;
            }
        }

        Self { shapes, dirty }
    }

    fn proves_matching_shapes(&self, geom: TileCopyGeom) -> bool {
        let dim = usize::from(SNES_WRAM_MAP_DIM);
        for dy in 0..usize::from(geom.height) {
            let src_row = (usize::from(geom.src_y) + dy) * dim;
            let dst_row = (usize::from(geom.dst_y) + dy) * dim;
            for dx in 0..usize::from(geom.width) {
                let s = src_row + usize::from(geom.src_x) + dx;
                let d = dst_row + usize::from(geom.dst_x) + dx;
                if self.dirty[s] || self.dirty[d] || self.shapes[s] != self.shapes[d] {
                    return false;
                }
            }
        }
        true
    }
}

/// One valid, in-bounds 64x64 metatile `(src -> dst)` copy geometry.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
struct TileCopyGeom {
    pub(crate) src_x: u16,
    pub(crate) src_y: u16,
    pub(crate) width: u16,
    pub(crate) height: u16,
    pub(crate) dst_x: u16,
    pub(crate) dst_y: u16,
}

impl TileCopyGeom {
    pub(crate) const fn src_rect(self) -> TileCopyRect {
        TileCopyRect {
            x: self.src_x,
            y: self.src_y,
            width: self.width,
            height: self.height,
        }
    }

    pub(crate) const fn dst_rect(self) -> TileCopyRect {
        TileCopyRect {
            x: self.dst_x,
            y: self.dst_y,
            width: self.width,
            height: self.height,
        }
    }

    pub(crate) const fn is_disjoint(self) -> bool {
        !rects_overlap(self.src_rect(), self.dst_rect())
    }
}

const fn rects_overlap(a: TileCopyRect, b: TileCopyRect) -> bool {
    a.x < b.x + b.width && b.x < a.x + a.width && a.y < b.y + b.height && b.y < a.y + a.height
}

/// Parses and bounds-checks the 64x64 metatile geometry of an 8-byte `0xE4`/`0xE5` instruction.
fn parse_copy_tiles_geom(bytes: &[u8]) -> Result<TileCopyGeom, TileCopySkipReason> {
    if bytes.len() < 8 {
        return Err(TileCopySkipReason::Truncated);
    }
    let sx0 = bytes[1];
    let sy0 = bytes[2];
    let sx1 = bytes[3];
    let sy1 = bytes[4];
    let dx0 = bytes[5];
    let dy0 = bytes[6];

    if sx1 < sx0 || sy1 < sy0 {
        return Err(TileCopySkipReason::InvertedRect);
    }
    let src_x = u16::from(sx0);
    let src_y = u16::from(sy0);
    let width = u16::from(sx1 - sx0) + 1;
    let height = u16::from(sy1 - sy0) + 1;
    let dst_x = u16::from(dx0);
    let dst_y = u16::from(dy0);

    if src_x + width > SNES_WRAM_MAP_DIM
        || src_y + height > SNES_WRAM_MAP_DIM
        || dst_x + width > SNES_WRAM_MAP_DIM
        || dst_y + height > SNES_WRAM_MAP_DIM
    {
        return Err(TileCopySkipReason::OutOfBounds);
    }

    Ok(TileCopyGeom {
        src_x,
        src_y,
        width,
        height,
        dst_x,
        dst_y,
    })
}

/// Tracks disjoint `(src -> dst)` plane equivalences proven to hold along every
/// control-flow path reaching the current decompilation point in one handler.
///
/// Any subsequent in-bounds `0xE4`/`0xE5` (including skipped ones) whose destination
/// overlaps a tracked entry's `src` or `dst` invalidates that entry.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub(crate) struct TileCopySyncState {
    synced: BTreeMap<TileCopyGeom, u8>,
}

impl TileCopySyncState {
    fn prior_flags(&self, geom: TileCopyGeom) -> u8 {
        if !geom.is_disjoint() {
            return 0;
        }
        self.synced.get(&geom).copied().unwrap_or(0)
    }

    fn invalidate_overlapping(&mut self, written_dst: TileCopyRect) {
        self.synced.retain(|geom, _| {
            !rects_overlap(geom.src_rect(), written_dst)
                && !rects_overlap(geom.dst_rect(), written_dst)
        });
    }

    fn record_copy(&mut self, geom: TileCopyGeom, flags: u8) {
        if flags == 0 {
            return;
        }
        let prior_same = self.prior_flags(geom);
        self.invalidate_overlapping(geom.dst_rect());
        if geom.is_disjoint() {
            self.synced.insert(geom, prior_same | flags);
        }
    }

    pub(crate) fn intersect(&self, other: &Self) -> Self {
        let mut out = BTreeMap::new();
        for (&geom, &a) in &self.synced {
            if let Some(&b) = other.synced.get(&geom) {
                let both = a & b;
                if both != 0 {
                    out.insert(geom, both);
                }
            }
        }
        Self { synced: out }
    }

    /// Return the projected copy and the number of source opcodes it consumed.
    /// Both E4 and E5 encode one opcode, six geometry bytes and one flag byte.
    pub(crate) fn project(
        &mut self,
        bytes: &[u8],
        has_l3: bool,
        shape_proof: Option<&StaticShapeProof>,
    ) -> Result<(DecodedTileCopy, usize), TileCopySkipReason> {
        let geom = match parse_copy_tiles_geom(bytes) {
            Ok(geom) => geom,
            Err(reason) => {
                self.clear();
                return Err(reason);
            }
        };
        let opcode = bytes[0];
        let flags = bytes[7];
        let prior = self.prior_flags(geom);
        let static_shape_match = shape_proof.is_some_and(|p| p.proves_matching_shapes(geom));
        let decode = |mask| project_planes(geom, opcode, mask, has_l3, prior, static_shape_match);
        match decode(flags) {
            Ok(decoded) => {
                self.record_copy(geom, flags);
                Ok((decoded, 1))
            }
            Err(reason) => {
                // A split write can precede its complement. Only fold adjacent
                // writes with the same timing and geometry. Overlap changes
                // the second source during forward copy ($C0:B096).
                if matches!(
                    reason,
                    TileCopySkipReason::SplitBank | TileCopySkipReason::SplitCollision
                ) && geom.is_disjoint()
                    && let Some(next) = bytes.get(8..16)
                    && next[..7] == bytes[..7]
                    && let Ok(decoded) = decode(flags | next[7])
                {
                    self.record_copy(geom, flags | next[7]);
                    return Ok((decoded, 2));
                }
                if flags != 0 {
                    self.invalidate_overlapping(geom.dst_rect());
                }
                Err(reason)
            }
        }
    }

    pub(crate) fn clear(&mut self) {
        self.synced.clear();
    }
}

/// Decodes one standalone 8-byte `0xE4` (`$C0:3D97`) or `0xE5` (`$C0:3DC5`) tile-copy instruction.
#[cfg(test)]
pub(super) fn decode_copy_tiles_op(
    bytes: &[u8],
    has_l3: bool,
) -> Result<DecodedTileCopy, TileCopySkipReason> {
    decode_copy_tiles_op_with_prior(bytes, has_l3, 0)
}

/// Decodes one 8-byte `0xE4`/`0xE5` instruction given `prior_flags` already proven
/// identical between disjoint `src` and `dst` rectangles at this program point.
#[cfg(test)]
pub(super) fn decode_copy_tiles_op_with_prior(
    bytes: &[u8],
    has_l3: bool,
    prior_flags: u8,
) -> Result<DecodedTileCopy, TileCopySkipReason> {
    let geom = parse_copy_tiles_geom(bytes)?;
    project_planes(geom, bytes[0], bytes[7], has_l3, prior_flags, false)
}

fn project_planes(
    geom: TileCopyGeom,
    opcode: u8,
    flags: u8,
    has_l3: bool,
    prior_flags: u8,
    static_shape_match: bool,
) -> Result<DecodedTileCopy, TileCopySkipReason> {
    debug_assert!(matches!(opcode, 0xE4 | 0xE5));

    if flags == 0 {
        return Err(TileCopySkipReason::ZeroFlags);
    }

    // Retail `$C0:AF4E` stores L1/L2 low bytes separately from `p0` bank bits.
    // Pre-expanded `TileCell`s copy both low byte and bank bit together, so
    // split-bank operations cannot be approximated without corrupting bank state,
    // except where `prior_flags` proves the bank bit is already identical between
    // disjoint `src` and `dst` (e.g. paired `0x3B` followed by `0x3C` on the same rect).
    let prior = if geom.is_disjoint() { prior_flags } else { 0 };
    let prior_p0_full = (prior & FLAG_P0_FULL) != 0;
    let prior_l1_bank = prior_p0_full || (prior & FLAG_L1_BANK) != 0;
    let prior_l2_bank = prior_p0_full || (prior & FLAG_L2_BANK) != 0;
    let prior_p2 = (prior & FLAG_P2) != 0;

    let l1_lo = (flags & FLAG_L1_LO) != 0;
    let l2_lo = (flags & FLAG_L2_LO) != 0;
    let l1_bank = (flags & (FLAG_P0_FULL | FLAG_L1_BANK)) != 0;
    let l2_bank = (flags & (FLAG_P0_FULL | FLAG_L2_BANK)) != 0;
    let l1_split = !prior_l1_bank && l1_lo != l1_bank;
    let l2_split = !prior_l2_bank && l2_lo != l2_bank;
    if l1_split || l2_split {
        return Err(TileCopySkipReason::SplitBank);
    }

    let mut mask = 0u8;
    if l1_lo {
        mask |= TILE_COPY_MASK_BG1;
    }
    if l2_lo {
        mask |= TILE_COPY_MASK_BG2;
    }
    if has_l3 && (flags & FLAG_L3) != 0 {
        mask |= TILE_COPY_MASK_BG3;
    }
    // Both collision projections depend on p0 and p2. Copying terrain
    // alone must not replace the destination's shape with the source's
    // unless `prior_flags` or map-wide `static_shape_match` proves `p0 >> 2`
    // is already identical between `src` and `dst`.
    let shape_written = (flags & FLAG_P0_FULL) != 0;
    let terrain_written = (flags & FLAG_P2) != 0;
    let shape_already_synced = prior_p0_full || static_shape_match;
    let shape_changed = shape_written && !shape_already_synced;
    let terrain_changed = terrain_written && !prior_p2;
    let shape_synced_after = shape_written || shape_already_synced;
    let terrain_synced_after = terrain_written || prior_p2;
    if (shape_written && terrain_written)
        || ((shape_changed || terrain_changed) && shape_synced_after && terrain_synced_after)
    {
        mask |= TILE_COPY_MASK_COLLISION;
    }
    let has_split_collision =
        (shape_changed && !terrain_synced_after) || (terrain_changed && !shape_synced_after);
    if mask == 0 {
        if has_split_collision {
            return Err(TileCopySkipReason::SplitCollision);
        }
        return Err(TileCopySkipReason::UnmodeledPlanesOnly);
    }

    Ok(DecodedTileCopy {
        opcode,
        src_x: geom.src_x,
        src_y: geom.src_y,
        width: geom.width,
        height: geom.height,
        dst_x: geom.dst_x,
        dst_y: geom.dst_y,
        mask,
        has_unmodeled_p1: (flags & FLAG_P1) != 0,
        has_split_collision,
    })
}

#[test]
fn source_clobber_invalidates_copy_evidence_at_a_branch_join() {
    // TileCopySyncState invalidates on src or dst overlap and intersects across branches.
    let g_ab = parse_copy_tiles_geom(&[0xE4, 8, 9, 11, 10, 14, 14, 0x3B]).unwrap();
    let mut state = TileCopySyncState::default();
    state.record_copy(g_ab, 0x3B);
    assert_eq!(state.prior_flags(g_ab), 0x3B);

    let mut branch_a = state.clone();
    let g_cd = parse_copy_tiles_geom(&[0xE4, 23, 8, 26, 9, 8, 9, 0x3B]).unwrap();
    // Writing to (8,9) clobbers g_ab's source rect.
    branch_a.record_copy(g_cd, 0x3B);
    assert_eq!(branch_a.prior_flags(g_ab), 0);
    assert_eq!(branch_a.prior_flags(g_cd), 0x3B);

    let joined = state.intersect(&branch_a);
    assert_eq!(joined.prior_flags(g_ab), 0);
    assert_eq!(joined.prior_flags(g_cd), 0);
}

#[test]
fn static_shape_proof_enables_collision_for_invariant_matching_p0_and_rejects_diff_or_mutation() {
    let mut raw = RawMap {
        l1_w: 32,
        l1_h: 32,
        l2_w: 32,
        l2_h: 32,
        l3_w: 0,
        l3_h: 0,
        has_l3: false,
        bg3_blend: pendulum_schema::BlendMode::Normal,
        l1: vec![0; 32 * 32],
        l2: vec![0; 32 * 32],
        l3: Vec::new(),
        metatile_banks: vec![0; 32 * 32],
        metatile_shapes: vec![0; 32 * 32],
        solid: vec![false; 32 * 32],
    };
    // 1. All cells in src (16..=19, 2..=3) and dst (4..=7, 6..=7) have shape 0, no p0 writes.
    let copy_71 = [0xE5, 16, 2, 19, 3, 4, 6, 0x71];
    let proof_clean = StaticShapeProof::new(&raw, &copy_71, &[0]);
    let mut sync = TileCopySyncState::default();
    let (decoded, count) = sync
        .project(&copy_71, false, Some(&proof_clean))
        .expect("0x71 with matching invariant p0 shapes emits BG1 | COLLISION");
    assert_eq!(count, 1);
    assert_eq!(decoded.mask, TILE_COPY_MASK_BG1 | TILE_COPY_MASK_COLLISION);
    assert!(!decoded.has_split_collision);

    // P2-only (0x20) also projects cleanly onto COLLISION when shapes match statically.
    let copy_20 = [0xE4, 16, 2, 19, 3, 8, 6, 0x20];
    let mut sync_p2 = TileCopySyncState::default();
    let (decoded_p2, _) = sync_p2
        .project(&copy_20, false, Some(&proof_clean))
        .expect("0x20 with matching invariant p0 shapes emits COLLISION");
    assert_eq!(decoded_p2.mask, TILE_COPY_MASK_COLLISION);
    assert!(!decoded_p2.has_split_collision);

    // 2. Changing a single cell's shape in dst invalidates the static proof.
    raw.metatile_shapes[7 * 32 + 7] = 1;
    let proof_mismatch = StaticShapeProof::new(&raw, &copy_71, &[0]);
    let mut sync_diff = TileCopySyncState::default();
    let (decoded_diff, _) = sync_diff
        .project(&copy_71, false, Some(&proof_mismatch))
        .expect("0x71 still emits BG1 visually when shapes differ");
    assert_eq!(decoded_diff.mask, TILE_COPY_MASK_BG1);
    assert!(decoded_diff.has_split_collision);
    assert_eq!(
        TileCopySyncState::default().project(&copy_20, false, Some(&proof_mismatch)),
        Ok((
            DecodedTileCopy {
                opcode: 0xE4,
                src_x: 16,
                src_y: 2,
                width: 4,
                height: 2,
                dst_x: 8,
                dst_y: 6,
                mask: TILE_COPY_MASK_COLLISION,
                has_unmodeled_p1: false,
                has_split_collision: false,
            },
            1
        )),
        "unrelated mismatch at (7,7) must not block clean dst (8..=11,6..=7)"
    );
    let copy_20_mismatch = [0xE4, 16, 2, 19, 3, 4, 6, 0x20];
    assert_eq!(
        TileCopySyncState::default().project(&copy_20_mismatch, false, Some(&proof_mismatch)),
        Err(TileCopySkipReason::SplitCollision),
        "0x20 must reject SplitCollision when even one cell's shape differs"
    );

    // 3. A map-wide FLAG_P0_FULL write copying a shape-1 cell into (16,2) marks src dirty,
    //    invalidating static proof for any later 0x71/0x20 reading from (16,2).
    raw.metatile_shapes[7 * 32 + 7] = 0; // restore dst
    raw.metatile_shapes[0] = 2; // shape-2 cell at (0,0)
    let mut ev_mut = Vec::new();
    ev_mut.extend_from_slice(&[0xE4, 0, 0, 0, 0, 16, 2, 0x2B]); // mutates shape at (16,2)
    ev_mut.extend_from_slice(&copy_71);
    let proof_mut = StaticShapeProof::new(&raw, &ev_mut, &[0]);
    let mut sync_mut = TileCopySyncState::default();
    let (decoded_mut, _) = sync_mut
        .project(&copy_71, false, Some(&proof_mut))
        .expect("0x71 still emits BG1 visually when src shape can be mutated");
    assert_eq!(decoded_mut.mask, TILE_COPY_MASK_BG1);
    assert!(decoded_mut.has_split_collision);
}
