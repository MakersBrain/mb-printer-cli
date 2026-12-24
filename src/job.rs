// SPDX-License-Identifier: AGPL-3.0-or-later
//! A document's head raster: rendered by mb-studio-render, then fitted to
//! the printer's head by mb-printer-core.
//!
//! The document side ends with the rendered mono page; the printer side
//! takes that page with the media it was rendered for and fits it as the
//! renderer's `render_for_printer` did before the document code left
//! mb-printer-core (story E2-21).
use mb_printer_core::{
    capabilities::PrinterDefinition,
    limits::PlanLimits,
    page::{self, MediaSpec},
    protocol::Raster,
    raster::MonoRaster,
};
use mb_studio_render::v5::{
    Document,
    render::{self, RenderOptions},
};
use std::io;

/// Renders `document` at `dpi` and fits it to `printer`'s head: the Brother
/// media fit, the rotation, the head placement and the packing of
/// `page::fit_to_head`, with the document's media.
pub fn render_for_printer(
    document: &Document,
    printer: &PrinterDefinition,
    dpi: u16,
) -> io::Result<Raster> {
    let mut document = document.clone();
    document.media.dpi = dpi;
    let rendered = render::render(
        &document,
        RenderOptions {
            max_pixels: 64 * 1024 * 1024,
            ..RenderOptions::default()
        },
    )
    .map_err(io::Error::other)?;
    // The two sides keep their own raster types; the page crosses as its
    // one-bit pixels, which the head fitting checks.
    let page = MonoRaster {
        width: rendered.width,
        height: rendered.height,
        pixels: rendered.pixels,
    };
    let media = MediaSpec {
        width_um: document.media.width,
        height_um: document.media.height,
        continuous: document.media.continuous,
    };
    page::fit_to_head(&page, printer, &media, &PlanLimits::default()).map_err(io::Error::other)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn document() -> Document {
        Document::from_json(include_str!("../tests/fixtures/canonical-document.json")).unwrap()
    }

    #[test]
    fn the_page_fills_the_head_of_a_fixed_width_printer() {
        let printer = mb_printer_core::capabilities::by_id("ql-1100").unwrap();
        let raster = render_for_printer(&document(), &printer, printer.dpi).unwrap();
        assert_eq!(Some(u32::from(raster.width_bytes) * 8), printer.width_px());
        assert_eq!(
            raster.data.len(),
            usize::from(raster.width_bytes) * raster.height as usize
        );
    }

    #[test]
    fn a_media_dependent_head_is_refused_with_the_fitting_text() {
        let printer = mb_printer_core::capabilities::by_id("d-series").unwrap();
        let error = render_for_printer(&document(), &printer, 203).unwrap_err();
        assert_eq!(error.to_string(), "printer has media-dependent head width");
    }
}
