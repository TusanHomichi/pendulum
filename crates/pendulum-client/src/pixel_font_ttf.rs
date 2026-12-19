//! Clean-room MIT pure-Rust synthesizer for Pendulum's 5x7 crisp bitmap pixel TrueType font.

use kit_bevy_shell::pixel_font::{PixelFontMeta, build_pixel_ttf};

const PENDULUM_PIXEL_META: PixelFontMeta<'static> = PixelFontMeta {
    family_name: "Pendulum Pixel",
    unique_id: "PendulumPixel-1.0",
    postscript_name: "PendulumPixel-Regular",
    vendor_tag: *b"PNDL",
};

/// Builds Pendulum's crisp 5x7 TrueType monospace pixel font in pure Rust.
pub(crate) fn build_classic_pixel_ttf() -> Vec<u8> {
    build_pixel_ttf(&PENDULUM_PIXEL_META)
}

#[cfg(test)]
mod tests {
    use bevy::prelude::*;
    use bevy::text::{FontCx, load_font_assets_into_font_collection};

    use super::*;

    fn table_checksum(data: &[u8]) -> u32 {
        let mut padded = data.to_vec();
        while !padded.len().is_multiple_of(4) {
            padded.push(0);
        }
        padded
            .as_chunks::<4>()
            .0
            .iter()
            .fold(0u32, |acc, c| acc.wrapping_add(u32::from_be_bytes(*c)))
    }

    #[test]
    fn builds_spec_compliant_sfnt_with_sorted_tables_and_valid_checksum_adjustment() {
        let ttf = build_classic_pixel_ttf();
        assert_eq!(&ttf[0..4], &[0x00, 0x01, 0x00, 0x00]);
        assert_eq!(ttf.len() % 4, 0);
        let num_tables = u16::from_be_bytes([ttf[4], ttf[5]]) as usize;
        let tags: Vec<[u8; 4]> = (0..num_tables)
            .map(|i| {
                let off = 12 + i * 16;
                [ttf[off], ttf[off + 1], ttf[off + 2], ttf[off + 3]]
            })
            .collect();
        let mut sorted = tags.clone();
        sorted.sort();
        assert_eq!(tags, sorted);
        assert_eq!(table_checksum(&ttf), 0xB1B0_AFBA);
    }

    #[test]
    fn registers_cleanly_in_bevy_font_collection_and_asset_pipeline() {
        let font = Font::from_bytes(build_classic_pixel_ttf());
        let mut cx = FontCx::default();
        let registered = cx.collection.register_fonts(font.data.clone(), None);
        assert!(!registered.is_empty(), "font must register cleanly");
        assert!(cx.collection.family_id("Pendulum Pixel").is_some());

        let mut app = App::new();
        app.insert_resource(Assets::<Font>::default());
        app.insert_resource(FontCx::default());
        app.add_systems(Update, load_font_assets_into_font_collection);

        let handle = app.world_mut().resource_mut::<Assets<Font>>().add(font);
        app.world_mut().spawn(TextFont {
            font: FontSource::Handle(handle.clone()),
            ..default()
        });
        app.update();

        let alias = app
            .world()
            .resource::<Assets<Font>>()
            .get(&handle)
            .expect("font asset present")
            .alias
            .clone();
        assert!(alias.starts_with("asset_id:"));
        assert!(
            app.world_mut()
                .resource_mut::<FontCx>()
                .collection
                .family_id("Pendulum Pixel")
                .is_some()
        );
    }
}
