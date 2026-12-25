//! The images of picture markers, fills and strokes: `data:` URIs, given to the engine as they are
//! when it reads their format. A Windows bitmap, which it doesn't, is made a PNG, with the colours
//! a picture fill replaces ([`Changes`]) replaced on the way.

use base64::Engine;
use base64::engine::general_purpose::STANDARD;
use serde_json::Value;

use super::colour::colour;
use super::value::{get, list, text};
use crate::Rgba;
use crate::cim::{Ctx, kind};
use crate::symbology::{MAX_PICTURE_BYTES, Picture};
use rustgis_data::loss::LossCode;
use rustgis_data::png::recoloured;

/// The largest bitmap read, in pixels.
const MAX_PIXELS: usize = 1 << 20;

/// Colours changed before an image is drawn: each old one to a new one, then all of them
/// multiplied by a tint.
struct Changes {
    swaps: Vec<(Rgba, Rgba)>,
    tint: Option<Rgba>,
}

impl Changes {
    fn read(layer: &Value, ctx: &mut Ctx) -> Changes {
        let mut swaps = Vec::new();
        for s in list(layer, "colorSubstitutions").iter().take(64) {
            if kind(s) == "CIMColorSubstitution" {
                ctx.seen(s);
            }
            let old = get(s, "oldColor").and_then(|c| colour(c, ctx));
            let new = get(s, "newColor").map(|c| colour(c, ctx).unwrap_or(Rgba::TRANSPARENT));
            if let (Some(old), Some(new)) = (old, new)
                && old != new
            {
                swaps.push((old, new));
            }
        }
        let tint = get(layer, "tintColor").and_then(|c| colour(c, ctx)).filter(|c| *c != Rgba::rgb(255, 255, 255));
        Changes { swaps, tint }
    }

    fn none(&self) -> bool {
        self.swaps.is_empty() && self.tint.is_none()
    }

    fn on(&self, c: Rgba) -> Rgba {
        let same = |a: Rgba| a.r() == c.r() && a.g() == c.g() && a.b() == c.b();
        let c = self.swaps.iter().find(|(old, _)| same(*old)).map_or(c, |(_, new)| *new);
        match self.tint {
            Some(Rgba(t)) => {
                let mut out = c.0;
                for (o, t) in out.iter_mut().zip(t) {
                    *o = (u16::from(*o) * u16::from(t) / 255) as u8;
                }
                Rgba(out)
            }
            None => c,
        }
    }
}

/// The image of the picture layer `layer`, kept, with its height over its width; `None`, noted,
/// when it can't be drawn.
pub(super) fn read(layer: &Value, ctx: &mut Ctx) -> Option<(Picture, f64)> {
    let changes = Changes::read(layer, ctx);
    let url = text(layer, "url");
    let (head, data) = url.split_once(',').unwrap_or(("", url));
    let lost = |ctx: &mut Ctx, why: &str| {
        ctx.dropped(LossCode::DroppedArcgisSymbol, format!("symbol pictures {why}"));
        None
    };
    if url.trim().is_empty() {
        return lost(ctx, "with no image");
    }
    if !head.to_lowercase().starts_with("data:") {
        return lost(ctx, "kept outside the file");
    }
    if data.len() > MAX_PICTURE_BYTES {
        return lost(ctx, "past 2 MiB");
    }
    let format = head.get(5..).and_then(|h| h.split(';').next()).unwrap_or_default().to_lowercase();
    if format.contains("emf") || format.contains("wmf") {
        return lost(ctx, "that are Windows metafiles (EMF)");
    }
    // (Some files break it into lines.)
    let mut data: String = data.chars().filter(|c| !c.is_whitespace()).collect();
    if data.starts_with("Qk") {
        // "BM", a bitmap whatever its address says.
        let Some(png) = STANDARD.decode(&data).ok().and_then(|b| bitmap(&b, &changes)) else {
            return lost(ctx, "that are bitmaps RustGIS can't read");
        };
        data = STANDARD.encode(png);
    } else if !changes.none() {
        let made = STANDARD.decode(&data).ok().and_then(|b| recoloured(&b, MAX_PIXELS as u32, |c| changes.on(Rgba(c)).0));
        match made {
            Some(png) => data = STANDARD.encode(png),
            None => ctx.approximated(LossCode::ApproximatedArcgisSymbol, "symbol pictures recolored in ArcGIS, drawn in their own colors"),
        }
    }
    keep(&data, ctx).or_else(|| lost(ctx, "RustGIS can't read"))
}

/// Keeps an image (base64) once the engine has checked it, with its height over its width.
pub(super) fn keep(data: &str, ctx: &mut Ctx) -> Option<(Picture, f64)> {
    let (data, aspect, _) = (ctx.images)(&format!("base64:{data}"), None).ok()?;
    let picture = Picture::read(&data);
    (!picture.is_default() && aspect.is_finite() && aspect > 0.0).then_some((picture, f64::from(aspect)))
}

/// A Windows bitmap (1, 4, 8, 16, 24 or 32 bits a pixel, uncompressed), recoloured, as a PNG.
fn bitmap(b: &[u8], changes: &Changes) -> Option<Vec<u8>> {
    let u16_at = |i: usize| Some(u16::from_le_bytes(b.get(i..i.checked_add(2)?)?.try_into().ok()?));
    let i32_at = |i: usize| Some(i32::from_le_bytes(b.get(i..i.checked_add(4)?)?.try_into().ok()?));
    let size = |v: i32| usize::try_from(v.unsigned_abs()).ok();
    let (pixels, header) = (size(i32_at(10)?)?, size(i32_at(14)?)?);
    let (w, h) = (size(i32_at(18)?)?, size(i32_at(22)?)?);
    let (bits, packed) = (usize::from(u16_at(28)?), i32_at(30)?);
    let area = w.checked_mul(h).filter(|a| (1..=MAX_PIXELS).contains(a))?;
    // Uncompressed, or 32 bits a pixel with its usual masks.
    if header < 40 || !(packed == 0 || (packed == 3 && bits == 32)) || !matches!(bits, 1 | 4 | 8 | 16 | 24 | 32) {
        return None;
    }
    let palette = 14 + header;
    let stride = (w * bits).div_ceil(32) * 4;
    let mut rgba = Vec::with_capacity(area * 4);
    let mut clear = true;
    for row in 0..h {
        // Bottom row first, unless its height is negative.
        let line = if i32_at(22)? > 0 { h - 1 - row } else { row };
        let line = b.get(pixels.checked_add(line * stride)?..)?;
        for x in 0..w {
            let indexed = |i: usize| {
                let c = b.get(palette + i * 4..palette + i * 4 + 4)?;
                Some([*c.get(2)?, *c.get(1)?, *c.first()?, 255])
            };
            let c = match bits {
                1 | 4 | 8 => {
                    let byte = usize::from(*line.get(x * bits / 8)?);
                    indexed((byte >> (8 - bits - (x * bits) % 8)) & ((1 << bits) - 1))?
                }
                16 => {
                    let v = u16::from_le_bytes([*line.get(x * 2)?, *line.get(x * 2 + 1)?]);
                    let five = |s: u32| ((u32::from(v >> s) & 31) * 255 / 31) as u8;
                    [five(10), five(5), five(0), 255]
                }
                _ => {
                    let at = x * bits / 8;
                    let p = line.get(at..at + bits / 8)?;
                    clear &= p.get(3).is_none_or(|a| *a == 0);
                    [*p.get(2)?, *p.get(1)?, *p.first()?, p.get(3).copied().unwrap_or(255)]
                }
            };
            rgba.push(c);
        }
    }
    // The fourth byte of a 32-bit bitmap is unused where it is always 0.
    let opaque = bits != 32 || clear;
    let bytes: Vec<u8> = rgba.into_iter().flat_map(|[r, g, b, a]| changes.on(Rgba::new(r, g, b, if opaque { 255 } else { a })).0).collect();
    Some(png(w as u32, h as u32, &bytes))
}

/// A PNG (ISO/IEC 15948) of 8-bit RGBA pixels, its data stored uncompressed (RFC 1950, RFC 1951).
fn png(w: u32, h: u32, rgba: &[u8]) -> Vec<u8> {
    let mut raw = Vec::with_capacity(rgba.len() + h as usize);
    for row in rgba.chunks((w as usize * 4).max(1)) {
        raw.push(0);
        raw.extend_from_slice(row);
    }
    let mut data = vec![0x78, 0x01];
    let n = raw.chunks(0xFFFF).count();
    for (i, c) in raw.chunks(0xFFFF).enumerate() {
        let len = c.len() as u16;
        data.push(u8::from(i + 1 == n));
        data.extend(len.to_le_bytes());
        data.extend((!len).to_le_bytes());
        data.extend_from_slice(c);
    }
    let (mut a, mut b) = (1u32, 0u32);
    for v in &raw {
        a = (a + u32::from(*v)) % 65521;
        b = (b + a) % 65521;
    }
    data.extend(((b << 16) | a).to_be_bytes());
    let mut out = b"\x89PNG\r\n\x1a\n".to_vec();
    let mut chunk = |name: &[u8; 4], body: &[u8]| {
        out.extend((body.len() as u32).to_be_bytes());
        let from = out.len();
        out.extend_from_slice(name);
        out.extend_from_slice(body);
        let crc = out
            .get(from..)
            .unwrap_or_default()
            .iter()
            .fold(!0u32, |c, v| (0..8).fold(c ^ u32::from(*v), |c, _| if c & 1 == 1 { (c >> 1) ^ 0xEDB8_8320 } else { c >> 1 }));
        out.extend((!crc).to_be_bytes());
    };
    let mut head = Vec::new();
    head.extend(w.to_be_bytes());
    head.extend(h.to_be_bytes());
    head.extend([8, 6, 0, 0, 0]);
    chunk(b"IHDR", &head);
    chunk(b"IDAT", &data);
    chunk(b"IEND", &[]);
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A 2 by 2 bitmap of one bit a pixel: black and white, white below the black corner.
    fn one_bit() -> Vec<u8> {
        let mut b = b"BM".to_vec();
        b.extend([0; 8]);
        b.extend(62u32.to_le_bytes());
        b.extend(40u32.to_le_bytes());
        b.extend(2i32.to_le_bytes());
        b.extend(2i32.to_le_bytes());
        b.extend(1u16.to_le_bytes());
        b.extend(1u16.to_le_bytes());
        b.extend([0; 24]);
        b.extend([0, 0, 0, 0, 255, 255, 255, 0]);
        // Bottom row: both white; top row: black, white.
        b.extend([0b1100_0000, 0, 0, 0, 0b0100_0000, 0, 0, 0]);
        b
    }

    #[test]
    fn a_bitmap_is_recoloured_top_row_first() {
        let red = Rgba::rgb(200, 0, 0);
        let changes = Changes { swaps: vec![(Rgba::rgb(0, 0, 0), red), (Rgba::rgb(255, 255, 255), Rgba::TRANSPARENT)], tint: None };
        let png = bitmap(&one_bit(), &changes).unwrap();
        // Stored: a filter byte, then the row's pixels.
        let at = png.windows(4).position(|w| w == b"IDAT").unwrap() + 4 + 2 + 5;
        assert_eq!(&png[at..at + 9], &[0, 200, 0, 0, 255, 0, 0, 0, 0]);
        assert_eq!(&png[at + 9..at + 18], &[0; 9]);
    }

    #[test]
    fn an_image_in_lines_is_read_whole() {
        let mut report = crate::cim::Report::default();
        let mut given = Vec::new();
        let mut images = |s: &str, _: Option<&crate::qgis::SvgColours>| {
            given.push(s.to_string());
            Ok::<_, (&'static str, bool)>((s.trim_start_matches("base64:").to_string(), 1.0f32, false))
        };
        let v = serde_json::json!({"type": "CIMPictureFill", "url": "data:image/jpeg;base64,/9j/\r\n4AAQ\nSkZJ"});
        let mut ctx = Ctx::new("", &mut images, &mut report);
        assert!(read(&v, &mut ctx).is_some());
        assert_eq!(given, ["base64:/9j/4AAQSkZJ"]);
    }

    #[test]
    fn a_picture_takes_its_tint() {
        let mut white = Vec::new();
        rustgis_data::png::write_rgba(&mut white, 2, 1, |row| row.copy_from_slice(&[255, 255, 255, 200, 0, 0, 0, 255])).unwrap();
        let read_with = |tint: serde_json::Value, bytes: &[u8]| {
            let mut report = crate::cim::Report::default();
            let mut given = String::new();
            let mut images = |s: &str, _: Option<&crate::qgis::SvgColours>| {
                given = s.trim_start_matches("base64:").to_string();
                Ok::<_, (&'static str, bool)>((given.clone(), 0.5f32, false))
            };
            let v = serde_json::json!({"type": "CIMPictureMarker", "url": format!("data:image/png;base64,{}", STANDARD.encode(bytes)),
                "tintColor": {"type": "CIMRGBColor", "values": tint}});
            let mut ctx = Ctx::new("", &mut images, &mut report);
            assert!(read(&v, &mut ctx).is_some());
            (STANDARD.decode(given).unwrap(), report.notes.len())
        };
        let (blue, notes) = read_with(serde_json::json!([102, 133, 255, 100]), &white);
        let pixels = std::cell::RefCell::new(Vec::new());
        recoloured(&blue, 10, |c| {
            pixels.borrow_mut().push(c);
            c
        });
        assert_eq!((pixels.into_inner(), notes), (vec![[102, 133, 255, 200], [0, 0, 0, 255]], 0));
        // Untinted, the picture stays as it is; one that doesn't decode is said.
        assert_eq!(read_with(serde_json::json!([255, 255, 255, 100]), &white), (white.clone(), 0));
        assert_eq!(read_with(serde_json::json!([1, 2, 3, 100]), b"GIF89a").1, 1);
    }

    #[test]
    fn a_cut_or_absurd_bitmap_is_none() {
        let b = one_bit();
        let none = Changes { swaps: Vec::new(), tint: None };
        for n in 0..b.len() - 4 {
            assert!(bitmap(&b[..n], &none).is_none(), "{n}");
        }
        let mut big = b.clone();
        big[18..22].copy_from_slice(&i32::MIN.to_le_bytes());
        assert!(bitmap(&big, &none).is_none());
    }
}
