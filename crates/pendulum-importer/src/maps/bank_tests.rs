use super::RawMap;
use super::decode_raw_map;

#[test]
fn decode_raw_map_preserves_p0_metatile_bank_bits_across_rle_and_wrapping() {
    // L1 = 32x16 (512), L2 = 16x16 (256), L3 = 16x16 (256, enabled).
    let mut bytes = vec![0u8; 6 + 512 + 256 + 256];
    bytes[0] = 0x01;
    bytes[1] = 0x80;
    let l1_off = 6;
    let l2_off = l1_off + 512;
    let l3_off = l2_off + 256;

    bytes[l1_off..l1_off + 6].copy_from_slice(&[1, 1, 1, 1, 7, 7]);
    bytes[l2_off..l2_off + 6].copy_from_slice(&[1, 1, 1, 1, 9, 9]);
    bytes[l3_off] = 5;

    // Put the opposite selector in the second byte so a one-byte
    // indexing error flips both layers. The fourth cell also sets an
    // unrelated bit. The last record is a two-cell property run.
    bytes.extend_from_slice(&[0x01, 0x02, 0x00]);
    bytes.extend_from_slice(&[0x02, 0x01, 0x00]);
    bytes.extend_from_slice(&[0x03, 0x00, 0x00]);
    bytes.extend_from_slice(&[0x04, 0x03, 0x00]);
    bytes.extend_from_slice(&[0x87, 0x00, 0x00, 0x02]);

    let raw = decode_raw_map(&bytes).expect("raw map");
    assert_eq!((raw.l1_w, raw.l1_h, raw.l2_w, raw.l2_h), (32, 16, 16, 16));
    assert_eq!(raw.metatile_banks.len(), 512);
    assert_eq!(raw.metatile_banks[0], RawMap::L1_BANK_BIT);
    assert_eq!(raw.metatile_banks[1], RawMap::L2_BANK_BIT);
    assert_eq!(
        raw.metatile_banks[2],
        RawMap::L1_BANK_BIT | RawMap::L2_BANK_BIT
    );
    assert_eq!(raw.metatile_banks[3], 0);
    assert_eq!(
        raw.metatile_banks[4],
        RawMap::L1_BANK_BIT | RawMap::L2_BANK_BIT
    );
    assert_eq!(
        raw.metatile_banks[5],
        RawMap::L1_BANK_BIT | RawMap::L2_BANK_BIT
    );
    assert_eq!(raw.metatile_banks[6], 0);

    // A repeat count of zero encodes 256 cells. Both 8-bit grids stay
    // constant as the bank changes halfway down this map.
    let mut runs = bytes[..6 + 512 + 256 + 256].to_vec();
    runs.extend_from_slice(&[0x81, 0x02, 0, 0, 0x82, 0x01, 0, 0]);
    let expanded = decode_raw_map(&runs).expect("two property runs");
    assert_eq!(expanded.metatile_banks[..256], [RawMap::L1_BANK_BIT; 256]);
    assert_eq!(expanded.metatile_banks[256..], [RawMap::L2_BANK_BIT; 256]);

    // Public 8-bit grid fields remain intact alongside 9-bit bank resolution.
    assert_eq!((raw.l1[0], raw.l2[1]), (1, 1));
    assert_eq!(
        (raw.l1_metatile(0, 0), raw.l2_metatile(0, 0)),
        (Some(257), Some(1))
    );
    assert_eq!(
        (raw.l1_metatile(1, 0), raw.l2_metatile(1, 0)),
        (Some(1), Some(257))
    );
    assert_eq!(
        (raw.l1_metatile(2, 0), raw.l2_metatile(2, 0)),
        (Some(257), Some(257))
    );
    assert_eq!(
        (raw.l1_metatile(3, 0), raw.l2_metatile(3, 0)),
        (Some(1), Some(1))
    );
    assert_eq!(
        (raw.l1_metatile(4, 0), raw.l2_metatile(5, 0)),
        (Some(263), Some(265))
    );
    // Wrapped L2 coordinates keep the bank bit paired with the wrapped L2 cell.
    assert_eq!(raw.l2_metatile(17, 0), Some(257));
    // L3 never applies L1/L2 p0 bank bits.
    assert_eq!(raw.l3_metatile(0, 0), Some(5));
}
