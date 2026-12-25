//! Characters of the symbol fonts installed on this machine, for the character markers of an
//! ArcGIS document: the importer draws each with its font's own outline ([`glyph`]) where the font
//! is here. No font is copied: a project keeps the shapes of the characters its symbols use.

use rustgis_map::cim::{FontGlyph, GlyphSeg as Seg};

/// The most segments read from one character (a crafted font's).
const MAX_SEGMENTS: usize = 20_000;

/// The character numbered `code` of the installed `family` (its bold face when `bold`). Waits for
/// the installed fonts to be indexed; in the browser there are none to read.
pub fn glyph(family: &str, bold: bool, code: u32) -> FontGlyph {
    if cfg!(target_arch = "wasm32") {
        return FontGlyph::OutOfReach;
    }
    match crate::families::find(family).and_then(|i| crate::families::installed().get(usize::from(i))) {
        Some(found) => of_family(found, bold, code),
        None => FontGlyph::NotInstalled,
    }
}

fn of_family(family: &crate::families::Family, bold: bool, code: u32) -> FontGlyph {
    let Some((face, _)) = crate::families::pick(family, bold, false) else { return FontGlyph::NotInstalled };
    // (A file that can't be read is as good as none.)
    let Some(bytes) = crate::families::bytes(face) else { return FontGlyph::NotInstalled };
    ttf_parser::Face::parse(bytes, face.index).map_or(FontGlyph::NotInstalled, |f| of_face(&f, code))
}

fn of_face(face: &ttf_parser::Face, code: u32) -> FontGlyph {
    let Some(id) = id(face, code) else { return FontGlyph::NoCharacter };
    let mut outline = Outline::default();
    // (None, too, for a character without an outline.)
    let drawn = face.outline_glyph(id, &mut outline).is_some();
    if !drawn || outline.points.is_empty() {
        return FontGlyph::Drawn(Vec::new());
    }
    if outline.segs.len() >= MAX_SEGMENTS {
        return FontGlyph::NoCharacter;
    }
    let em = f64::from(face.units_per_em()).max(1.0);
    let (low, high) = outline.points.iter().fold((f64::INFINITY, f64::NEG_INFINITY), |(l, h), y| (l.min(*y), h.max(*y)));
    let (x, y) = (f64::from(face.glyph_hor_advance(id).unwrap_or(0)) / 2.0, (low + high) / 2.0);
    let at = |p: [f64; 2]| [(p[0] - x) / em, (p[1] - y) / em];
    let segs = outline.segs.into_iter().map(|s| match s {
        Seg::Move(p) => Seg::Move(at(p)),
        Seg::Line(p) => Seg::Line(at(p)),
        Seg::Cubic(a, b, p) => Seg::Cubic(at(a), at(b), at(p)),
        Seg::Close => Seg::Close,
    });
    FontGlyph::Drawn(segs.collect())
}

/// The glyph of character `code`. A symbol font's table (Windows encoding 0) lists its characters
/// from U+F000, and ArcGIS numbers them from 0 or as listed; other tables list Unicode, and an old
/// font may have the Macintosh one alone.
fn id(face: &ttf_parser::Face, code: u32) -> Option<ttf_parser::GlyphId> {
    use ttf_parser::PlatformId;
    let low = if (0xF000..=0xF0FF).contains(&code) { code - 0xF000 } else { code };
    let codes = if low <= 0xFF { [Some(low + 0xF000), Some(low)] } else { [Some(code), None] };
    let tables = || face.tables().cmap.into_iter().flat_map(|c| c.subtables);
    let find = |table: ttf_parser::cmap::Subtable| codes.into_iter().flatten().find_map(|c| table.glyph_index(c)).filter(|id| id.0 != 0);
    let symbols = tables().filter(|t| t.platform_id == PlatformId::Windows && t.encoding_id == 0).find_map(find);
    let unicode = || tables().filter(|t| t.is_unicode()).find_map(find);
    let old = || tables().filter(|t| t.platform_id == PlatformId::Macintosh).find_map(find);
    symbols.or_else(unicode).or_else(old)
}

/// An outline in the font's units, and the heights its curves turn at and pass through.
#[derive(Default)]
struct Outline {
    segs: Vec<Seg>,
    points: Vec<f64>,
    at: [f64; 2],
}

impl Outline {
    fn add(&mut self, seg: Seg, to: [f64; 2]) {
        if self.segs.len() < MAX_SEGMENTS {
            self.segs.push(seg);
            self.points.push(to[1]);
        }
        self.at = to;
    }
}

impl ttf_parser::OutlineBuilder for Outline {
    fn move_to(&mut self, x: f32, y: f32) {
        let p = [f64::from(x), f64::from(y)];
        self.add(Seg::Move(p), p);
    }

    fn line_to(&mut self, x: f32, y: f32) {
        let p = [f64::from(x), f64::from(y)];
        self.add(Seg::Line(p), p);
    }

    fn quad_to(&mut self, x1: f32, y1: f32, x: f32, y: f32) {
        // The same curve as a cubic: its handles two thirds of the way to the one of the quadratic.
        let (q, p, from) = ([f64::from(x1), f64::from(y1)], [f64::from(x), f64::from(y)], self.at);
        let two = |a: [f64; 2]| [a[0] + (q[0] - a[0]) * 2.0 / 3.0, a[1] + (q[1] - a[1]) * 2.0 / 3.0];
        self.cubic(two(from), two(p), p);
    }

    fn curve_to(&mut self, x1: f32, y1: f32, x2: f32, y2: f32, x: f32, y: f32) {
        self.cubic([f64::from(x1), f64::from(y1)], [f64::from(x2), f64::from(y2)], [f64::from(x), f64::from(y)]);
    }

    fn close(&mut self) {
        self.segs.push(Seg::Close);
    }
}

impl Outline {
    fn cubic(&mut self, a: [f64; 2], b: [f64; 2], p: [f64; 2]) {
        let from = self.at;
        self.add(Seg::Cubic(a, b, p), p);
        // The heights within it where it turns: where its slope, a quadratic, is 0.
        let (d0, d1, d2) = (a[1] - from[1], b[1] - a[1], p[1] - b[1]);
        let (k, l, m) = (d0 - 2.0 * d1 + d2, 2.0 * (d1 - d0), d0);
        let roots = if k.abs() < 1e-9 {
            [-m / l, f64::NAN]
        } else {
            let r = (l * l - 4.0 * k * m).sqrt();
            [(-l + r) / (2.0 * k), (-l - r) / (2.0 * k)]
        };
        for t in roots.into_iter().filter(|t| *t > 0.0 && *t < 1.0) {
            let u = 1.0 - t;
            let y = u * u * u * from[1] + 3.0 * u * u * t * a[1] + 3.0 * u * t * t * b[1] + t * t * t * p[1];
            self.points.push(y);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A TrueType font made here, named `name`: 1000 units to the em, its glyph 1 a rectangle from
    /// (100, 0) to (300, 400) with an advance of 600, glyph 2 (a space) empty; `chars` map to them
    /// in a table of the Windows platform's `encoding` (0 a symbol font's, 1 Unicode).
    fn font(name: &str, encoding: u16, chars: &[(u16, u16)]) -> Vec<u8> {
        let words = |v: &[i32]| v.iter().flat_map(|w| (*w as u16).to_be_bytes()).collect::<Vec<u8>>();
        // One contour of four corners, clockwise; its flags say on the curve, two-byte steps.
        let mut glyf = words(&[1, 100, 0, 300, 400, 3, 0]);
        glyf.extend([1u8; 4]);
        glyf.extend(words(&[100, 0, 200, 0, 0, 400, 0, -400]));
        let mut head = words(&[1, 0, 1, 0, 0, 0, 0x5F0F, 0x3CF5, 0, 1000]);
        head.extend([0u8; 16]);
        head.extend(words(&[100, 0, 300, 400, 0, 8, 2, 0, 0]));
        let mut chars = chars.to_vec();
        chars.sort_unstable();
        let segs = chars.len() as i32 + 1;
        let mut cmap = words(&[0, 1, 3, encoding.into(), 0, 12, 4, 16 + 8 * segs, 0, 2 * segs, 0, 0, 0]);
        let column = |f: &dyn Fn((u16, u16)) -> u16, last: u16| {
            chars.iter().map(|c| f(*c)).chain([last]).flat_map(u16::to_be_bytes).collect::<Vec<u8>>()
        };
        cmap.extend(column(&|c| c.0, 0xFFFF));
        cmap.extend([0, 0]);
        cmap.extend(column(&|c| c.0, 0xFFFF));
        cmap.extend(column(&|c| c.1.wrapping_sub(c.0), 1));
        cmap.extend(column(&|_| 0, 0));
        let text: Vec<u8> = name.encode_utf16().flat_map(u16::to_be_bytes).collect();
        let mut names = words(&[0, 1, 18, 3, encoding.into(), 0x409, 1, text.len() as i32, 0]);
        names.extend(text);
        let tables: [(&[u8; 4], Vec<u8>); 8] = [
            (b"cmap", cmap),
            (b"glyf", glyf.clone()),
            (b"head", head),
            (b"hhea", words(&[1, 0, 800, -200, 0, 600, 0, 0, 0, 1, 0, 0, 0, 0, 0, 0, 0, 3])),
            (b"hmtx", words(&[600, 0, 600, 100, 600, 0])),
            // (Halved offsets: glyphs 0 and 2 are empty.)
            (b"loca", words(&[0, 0, glyf.len() as i32 / 2, glyf.len() as i32 / 2])),
            (b"maxp", words(&[1, 0, 3, 4, 1, 0, 0, 1, 0, 0, 0, 0, 0, 0, 0, 0])),
            (b"name", names),
        ];
        let mut out = words(&[1, 0, 8, 128, 3, 0]);
        let mut at = 12 + 16 * tables.len();
        for (tag, t) in &tables {
            out.extend(*tag);
            out.extend(0u32.to_be_bytes());
            out.extend((at as u32).to_be_bytes());
            out.extend((t.len() as u32).to_be_bytes());
            at += t.len().next_multiple_of(4);
        }
        for (_, t) in tables {
            out.extend(&t);
            out.resize(out.len().next_multiple_of(4), 0);
        }
        out
    }

    /// The rectangle of [`font`]: its advance (0 to 600) and its ink (0 to 400 high) about 0.
    fn drawn(g: &FontGlyph) -> bool {
        let FontGlyph::Drawn(segs) = g else { return false };
        let on: Vec<[f64; 2]> = segs.iter().filter_map(|s| if let Seg::Move(p) | Seg::Line(p) = s { Some(*p) } else { None }).collect();
        let near = |a: [f64; 2]| on.iter().any(|b| (a[0] - b[0]).abs() < 1e-9 && (a[1] - b[1]).abs() < 1e-9);
        [[-0.2, -0.2], [-0.2, 0.2], [0.0, 0.2], [0.0, -0.2]].into_iter().all(near)
            && on.iter().all(|p| (-0.2..=0.0).contains(&p[0]) && p[1].abs() <= 0.2)
    }

    #[test]
    fn a_symbol_fonts_characters_are_found_by_either_number() {
        let bytes = font("Made Up Signs", 0, &[(0xF041, 1), (0xF020, 2)]);
        let face = ttf_parser::Face::parse(&bytes, 0).unwrap();
        assert!(face.glyph_index('A').is_none(), "a symbol table isn't Unicode's");
        for code in [0x41, 0xF041] {
            assert!(drawn(&of_face(&face, code)), "{code}: {:?}", of_face(&face, code));
        }
        assert_eq!(of_face(&face, 0x20), FontGlyph::Drawn(Vec::new()), "a space");
        for code in [0x42, 0x141, 0xF042, 0x1_F041, u32::MAX] {
            assert_eq!(of_face(&face, code), FontGlyph::NoCharacter, "{code}");
        }
        let unicode = font("Made Up Signs", 1, &[(0x41, 1), (0x2603, 1)]);
        let face = ttf_parser::Face::parse(&unicode, 0).unwrap();
        assert!(drawn(&of_face(&face, 0x41)) && drawn(&of_face(&face, 0x2603)));
    }

    #[test]
    fn an_installed_font_is_read_from_its_file() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("signs.ttf"), font("Made Up Signs", 0, &[(0xF041, 1)])).unwrap();
        let families = crate::families::index(&[dir.path().to_path_buf()]);
        let [family] = families.as_slice() else { panic!("{families:?}") };
        assert_eq!(family.name, "Made Up Signs");
        // (A bold it hasn't is drawn as it is.)
        assert!(drawn(&of_family(family, false, 0x41)) && drawn(&of_family(family, true, 0x41)));
        assert_eq!(of_family(family, false, 0x42), FontGlyph::NoCharacter);
        assert_eq!(glyph("Made Up Signs Nobody Has", false, 0x41), FontGlyph::NotInstalled);
    }

    #[test]
    fn a_curves_ink_reaches_where_it_turns() {
        use ttf_parser::OutlineBuilder;
        let mut o = Outline::default();
        o.move_to(0.0, 0.0);
        o.quad_to(50.0, 100.0, 100.0, 0.0);
        // A quadratic's top is halfway to its handle.
        assert!((o.points.iter().copied().fold(0.0, f64::max) - 50.0).abs() < 1e-9);
    }
}
