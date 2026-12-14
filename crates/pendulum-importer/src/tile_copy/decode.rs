//! Project instructions only when each exported tile, including its bank
//! bit, can be represented exactly by the generic map edit operation.
use super::*;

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
        let decode = |mask| project_planes(geom, opcode, mask, has_l3, prior);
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
    project_planes(geom, bytes[0], bytes[7], has_l3, prior_flags)
}

fn project_planes(
    geom: TileCopyGeom,
    opcode: u8,
    flags: u8,
    has_l3: bool,
    prior_flags: u8,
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
    // unless `prior_flags` proves `p0` is already synced from `src`.
    let shape_written = (flags & FLAG_P0_FULL) != 0;
    let terrain_written = (flags & FLAG_P2) != 0;
    let shape_changed = shape_written && !prior_p0_full;
    let terrain_changed = terrain_written && !prior_p2;
    let shape_synced_after = shape_written || prior_p0_full;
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
