//! Fill the first location's event pointer with synthetic object handlers.

use crate::EVENT_PTR_TABLE_OFFSET;
use crate::test_lzss::wrap_lzss_literals;

pub(super) fn write_load_event(bytes: &mut [u8], init: &[u8], hook: &[u8]) {
    const SLOT_BYTES: usize = 16 * 2;
    let mut ev = vec![0u8; 1 + SLOT_BYTES];
    ev[0] = 1;
    let mut append = |body: &[u8]| {
        let start = u16::try_from(ev.len() - 1).unwrap();
        ev.extend_from_slice(body);
        ev.push(0);
        start
    };
    let init = append(init);
    let hook = append(hook);
    let idle = append(&[]);
    for (i, dst) in ev[1..=SLOT_BYTES]
        .as_chunks_mut::<2>()
        .0
        .iter_mut()
        .enumerate()
    {
        let offset = match i {
            0 => init,
            1 => hook,
            _ => idle,
        };
        dst.copy_from_slice(&offset.to_le_bytes());
    }
    let stream = wrap_lzss_literals(&ev);
    bytes[0x37_0000..0x37_0000 + stream.len()].copy_from_slice(&stream);
    bytes[EVENT_PTR_TABLE_OFFSET..EVENT_PTR_TABLE_OFFSET + 3].copy_from_slice(&[0, 0, 0xF7]);
}
