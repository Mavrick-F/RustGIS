//! Character markers of symbol fonts, drawn as plain shapes: the fonts (Esri's, Microsoft's
//! Wingdings and Webdings) come with other programs, and none of their outlines is here. Each of
//! the characters maps use most is a circle, polygon, star, cross or arrow drawn from scratch, of
//! about the character's size; an unknown one is a small disc. The caller notes both. Where the font
//! itself is installed, [`FindGlyph`] gives the character's own outline and none of this is used.

pub use super::shape::Seg;
use super::shape::{Affine, Bounds, Path, bounds, moved};

/// Finds a character of an installed font: the family's name, whether its bold face is meant, and
/// the character's number.
pub type FindGlyph = fn(&str, bool, u32) -> FontGlyph;

/// What [`FindGlyph`] finds.
#[derive(Clone, Debug, PartialEq)]
pub enum FontGlyph {
    /// The character's outline, one em to a unit and y up, its advance centred on x = 0 and its ink
    /// on y = 0, as ArcGIS centres a character marker; filled by its turns (nonzero). Empty for a
    /// character that draws nothing (a space).
    Drawn(Vec<Seg>),
    /// The font is installed but has no such character.
    NoCharacter,
    NotInstalled,
    /// Installed fonts can't be read here (the browser).
    OutOfReach,
}

/// A shape of an em's size about its middle, y up: filled areas (even-odd) and lines `f64` ems wide.
pub(super) enum Part {
    Fill(Path),
    Line(Path, f64),
}

/// What a symbol font's character is drawn as, and whether it is one known here.
pub(super) fn shape(font: &str, code: u32) -> (Vec<Part>, bool) {
    // Symbol fonts have their characters at U+F000 too.
    let code = if (0xF000..=0xF0FF).contains(&code) { code - 0xF000 } else { code };
    let known = match font.trim().to_lowercase().as_str() {
        "esri default marker" => esri_default(code),
        "esri arrowhead" => (code == 38 || (33..=48).contains(&code)).then(|| vec![Part::Fill(head())]),
        "esri north" => Some(north()),
        "wingdings" => wingdings(code),
        "wingdings 2" => wingdings_2(code),
        "wingdings 3" => wingdings_3(code),
        "webdings" => webdings(code),
        _ => None,
    };
    match known {
        // ArcGIS places a character by the middle of its shape, not of its em.
        Some(parts) => (centred(parts), true),
        None => (vec![Part::Fill(disc(0.4))], false),
    }
}

/// `parts` with the middle of their box at the em's.
fn centred(parts: Vec<Part>) -> Vec<Part> {
    let boxes = parts.iter().filter_map(|p| match p {
        Part::Fill(p) | Part::Line(p, _) => bounds(p),
    });
    let Some(all) = boxes.reduce(Bounds::with) else { return parts };
    let [x, y] = all.middle();
    let by = Affine::shift(-x, -y);
    let at = |p: Part| match p {
        Part::Fill(p) => Part::Fill(moved(&p, by)),
        Part::Line(p, w) => Part::Line(moved(&p, by), w),
    };
    parts.into_iter().map(at).collect()
}

/// Whether a font's characters are pictures rather than text.
pub(super) fn is_symbol_font(font: &str, code: u32) -> bool {
    const TEXT: [&str; 24] = [
        "arial",
        "avenir",
        "bahnschrift",
        "book antiqua",
        "calibri",
        "cambria",
        "candara",
        "century",
        "comic",
        "consolas",
        "constantia",
        "corbel",
        "courier",
        "franklin",
        "garamond",
        "georgia",
        "gill sans",
        "helvetica",
        "impact",
        "noto",
        "segoe ui",
        "tahoma",
        "times",
        "trebuchet",
    ];
    const MORE: [&str; 8] = ["verdana", "roboto", "open sans", "lucida sans", "palatino", "microsoft", "dejavu", "liberation"];
    let font = font.trim().to_lowercase();
    if (0xE000..=0xF8FF).contains(&code) {
        return true;
    }
    !(font.is_empty() || TEXT.iter().chain(&MORE).any(|t| font.starts_with(t)) || code > 0xFF)
}

fn esri_default(code: u32) -> Option<Vec<Part>> {
    // Seven shapes, then the same as outlines: each about 0.62 em wide, as ArcGIS draws them.
    let of = |i: u32| {
        Some(match i {
            0 => disc(0.635),
            1 => square(0.62),
            2 => polygon(3, 0.359, 90.0),
            3 => polygon(5, 0.327, 90.0),
            4 => polygon(6, 0.311, 0.0),
            5 => polygon(8, 0.337, 22.5),
            6 => square(0.6),
            _ => return None,
        })
    };
    match code {
        33..=39 => Some(vec![Part::Fill(of(code - 33)?)]),
        40..=46 => Some(vec![Part::Line(moved(&of(code - 40)?, Affine::scale(0.93, 0.93)), 0.05)]),
        _ => None,
    }
}

fn wingdings(code: u32) -> Option<Vec<Part>> {
    Some(match code {
        108 => vec![Part::Fill(disc(0.72))],
        110 => vec![Part::Fill(square(0.72))],
        111 => vec![Part::Line(square(0.66), 0.06)],
        112 | 168 => vec![Part::Line(square(0.62), 0.1)],
        113 | 114 => vec![Part::Line(square(0.62), 0.08)],
        115 => vec![Part::Fill(polygon(4, 0.2, 0.0))],
        116 => vec![Part::Fill(moved(&polygon(4, 0.4, 0.0), Affine::scale(0.65, 1.0)))],
        117 => vec![Part::Fill(polygon(4, 0.42, 0.0))],
        118 => [[0.0, 0.21], [0.0, -0.21], [0.21, 0.0], [-0.21, 0.0]]
            .map(|[x, y]| Part::Fill(moved(&polygon(4, 0.18, 0.0), Affine::shift(x, y))))
            .into(),
        119 => vec![Part::Fill(polygon(4, 0.28, 0.0))],
        158 => vec![Part::Fill(disc(0.16))],
        159 => vec![Part::Fill(disc(0.35))],
        161 => vec![Part::Line(disc(0.66), 0.06)],
        162 => vec![Part::Line(disc(0.6), 0.12)],
        163 => vec![Part::Line(disc(0.52), 0.2)],
        164 | 165 => vec![Part::Line(disc(0.66), 0.06), Part::Fill(disc(0.28))],
        167 => vec![Part::Fill(square(0.32))],
        169 | 170 | 178 => vec![Part::Fill(star(4, 0.45, 0.16))],
        171 => vec![Part::Fill(star(5, 0.45, 0.18))],
        172 => vec![Part::Fill(star(6, 0.45, 0.2))],
        173 | 175 => vec![Part::Fill(star(8, 0.45, 0.24))],
        174 => vec![Part::Fill(star(12, 0.45, 0.3))],
        181 | 182 => vec![Part::Line(disc(0.72), 0.06), Part::Fill(star(5, 0.33, 0.13))],
        223..=230 => vec![Part::Fill(moved(&arrow(0.05, 0.34), towards(code - 223)))],
        231..=238 => vec![Part::Fill(moved(&arrow(0.12, 0.5), towards(code - 231)))],
        239..=242 => vec![Part::Line(moved(&arrow(0.26, 0.56), towards(code - 239)), 0.05)],
        249 => vec![Part::Line(rectangle(0.66, 0.34), 0.05)],
        250 => vec![Part::Line(square(0.3), 0.05)],
        251 => vec![Part::Line(cross(0.56, 45.0), 0.13)],
        252 => vec![Part::Line(tick(0.62), 0.13)],
        253 => vec![Part::Line(square(0.66), 0.06), Part::Line(cross(0.62, 45.0), 0.07)],
        254 => vec![Part::Line(square(0.66), 0.06), Part::Line(tick(0.5), 0.09)],
        _ => return None,
    })
}

fn wingdings_2(code: u32) -> Option<Vec<Part>> {
    Some(match code {
        79 | 83 | 84 => vec![Part::Line(cross(0.62, 45.0), 0.12)],
        80 => vec![Part::Line(tick(0.62), 0.13)],
        81 => vec![Part::Line(square(0.66), 0.06), Part::Line(cross(0.62, 45.0), 0.07)],
        82 => vec![Part::Line(square(0.66), 0.06), Part::Line(tick(0.5), 0.09)],
        149 | 150 => vec![Part::Fill(disc(0.16))],
        151 | 152 => vec![Part::Fill(disc(0.32))],
        153 => vec![Part::Fill(disc(0.55))],
        154 => vec![Part::Fill(disc(0.74))],
        155 | 156 => vec![Part::Line(disc(0.66), 0.06)],
        157 => vec![Part::Line(disc(0.58), 0.14)],
        158 | 159 => vec![Part::Line(disc(0.66), 0.06), Part::Fill(disc(0.24))],
        160 => vec![Part::Line(disc(0.66), 0.06), Part::Fill(disc(0.4))],
        161 => vec![Part::Fill(square(0.4))],
        162 => vec![Part::Fill(square(0.66))],
        163 | 164 => vec![Part::Line(square(0.62), 0.05)],
        165 | 166 => vec![Part::Line(square(0.56), 0.12)],
        167..=172 => vec![Part::Line(square(0.62), 0.05), Part::Fill(square(0.3))],
        173 => vec![Part::Fill(polygon(4, 0.24, 0.0))],
        174 => vec![Part::Fill(polygon(4, 0.42, 0.0))],
        175 | 176 => vec![Part::Line(polygon(4, 0.4, 0.0), 0.05)],
        177..=181 => vec![Part::Line(polygon(4, 0.4, 0.0), 0.05), Part::Fill(polygon(4, 0.2, 0.0))],
        182 | 183 => vec![Part::Fill(moved(&polygon(4, 0.4, 0.0), Affine::scale(0.6, 1.0)))],
        184 | 185 => vec![Part::Line(moved(&polygon(4, 0.4, 0.0), Affine::scale(0.6, 1.0)), 0.05)],
        190 => vec![Part::Fill(square(0.72))],
        191 => vec![Part::Fill(polygon(4, 0.48, 0.0))],
        192 => vec![Part::Fill(polygon(5, 0.42, 90.0))],
        193 => vec![Part::Fill(polygon(5, 0.42, 270.0))],
        194 => vec![Part::Fill(polygon(6, 0.42, 0.0))],
        195 => vec![Part::Fill(polygon(6, 0.42, 30.0))],
        196 | 197 => vec![Part::Fill(polygon(8, 0.42, 22.5))],
        198..=204 => vec![Part::Line(cross(0.7, 0.0), 0.03 + 0.03 * f64::from(code - 198))],
        205..=211 => vec![Part::Line(cross(0.7, 45.0), 0.03 + 0.03 * f64::from(code - 205))],
        212..=218 => vec![Part::Fill(star(6, 0.42, 0.05 + 0.02 * f64::from(code - 212)))],
        219..=225 => vec![Part::Fill(star(8, 0.42, 0.08 + 0.02 * f64::from(code - 219)))],
        226 | 227 => vec![Part::Fill(star(3, 0.45, 0.12))],
        228..=231 => vec![Part::Fill(star(4, 0.45, 0.16))],
        232..=234 => vec![Part::Fill(star(5, 0.45, 0.18))],
        235..=237 => vec![Part::Fill(star(6, 0.45, 0.24))],
        238 | 239 => vec![Part::Fill(star(8, 0.45, 0.28))],
        240..=242 => vec![Part::Fill(star(12, 0.45, 0.32))],
        _ => return None,
    })
}

fn wingdings_3(code: u32) -> Option<Vec<Part>> {
    let triangle = |angle: f64| polygon(3, 0.44, angle);
    Some(match code {
        112 => vec![Part::Fill(triangle(90.0))],
        113 => vec![Part::Fill(triangle(270.0))],
        114 => vec![Part::Line(triangle(90.0), 0.05)],
        115 => vec![Part::Line(triangle(270.0), 0.05)],
        116 => vec![Part::Fill(triangle(180.0))],
        117 => vec![Part::Fill(triangle(0.0))],
        118 => vec![Part::Line(triangle(180.0), 0.05)],
        119 => vec![Part::Line(triangle(0.0), 0.05)],
        120..=123 => {
            let turn = [0.0, 90.0, 270.0, 180.0].get(code as usize - 120).copied().unwrap_or(0.0);
            let corner = ring(&[[-0.33, 0.33], [0.33, -0.33], [-0.33, -0.33]]);
            vec![Part::Fill(moved(&corner, Affine::turn(turn)))]
        }
        _ => return None,
    })
}

fn webdings(code: u32) -> Option<Vec<Part>> {
    Some(match code {
        51 => vec![Part::Fill(polygon(3, 0.44, 180.0))],
        52 => vec![Part::Fill(polygon(3, 0.44, 0.0))],
        53 => vec![Part::Fill(polygon(3, 0.44, 90.0))],
        54 => vec![Part::Fill(polygon(3, 0.44, 270.0))],
        97 => vec![Part::Line(tick(0.62), 0.13)],
        99 => vec![Part::Line(square(0.72), 0.06)],
        103 => vec![Part::Fill(square(0.78))],
        110 => vec![Part::Fill(disc(0.74))],
        114 => vec![Part::Line(cross(0.62, 45.0), 0.12)],
        120 => vec![Part::Line(square(0.66), 0.06), Part::Line(cross(0.62, 45.0), 0.06)],
        _ => return None,
    })
}

/// The turn from pointing right to the `i`th of left, right, up, down and the four corners.
fn towards(i: u32) -> Affine {
    Affine::turn([180.0, 0.0, 90.0, 270.0, 135.0, 45.0, 225.0, 315.0].get(i as usize).copied().unwrap_or(0.0))
}

fn ring(points: &[[f64; 2]]) -> Path {
    let mut p: Path = points.iter().enumerate().map(|(i, q)| if i == 0 { Seg::Move(*q) } else { Seg::Line(*q) }).collect();
    p.push(Seg::Close);
    p
}

/// A circle `d` across.
pub(super) fn disc(d: f64) -> Path {
    let (r, k) = (d / 2.0, d / 2.0 * 0.552_284_75);
    vec![
        Seg::Move([0.0, r]),
        Seg::Cubic([k, r], [r, k], [r, 0.0]),
        Seg::Cubic([r, -k], [k, -r], [0.0, -r]),
        Seg::Cubic([-k, -r], [-r, -k], [-r, 0.0]),
        Seg::Cubic([-r, k], [-k, r], [0.0, r]),
        Seg::Close,
    ]
}

fn rectangle(w: f64, h: f64) -> Path {
    let (x, y) = (w / 2.0, h / 2.0);
    ring(&[[-x, -y], [-x, y], [x, y], [x, -y]])
}

fn square(side: f64) -> Path {
    rectangle(side, side)
}

/// A regular polygon with a corner at `angle` degrees, `r` from its middle.
fn polygon(n: u32, r: f64, angle: f64) -> Path {
    let at = |i: u32| (angle + 360.0 * f64::from(i) / f64::from(n)).to_radians().sin_cos();
    ring(&(0..n).map(at).map(|(sin, cos)| [r * cos, r * sin]).collect::<Vec<_>>())
}

/// A star of `n` points, one up.
fn star(n: u32, r: f64, inner: f64) -> Path {
    let corner = |i: u32| {
        let (sin, cos) = (90.0 + 180.0 * f64::from(i) / f64::from(n)).to_radians().sin_cos();
        let r = if i.is_multiple_of(2) { r } else { inner };
        [r * cos, r * sin]
    };
    ring(&(0..2 * n).map(corner).collect::<Vec<_>>())
}

/// Two bars crossing, turned `angle` degrees.
fn cross(size: f64, angle: f64) -> Path {
    let r = size / 2.0;
    moved(&[Seg::Move([-r, 0.0]), Seg::Line([r, 0.0]), Seg::Move([0.0, -r]), Seg::Line([0.0, r])], Affine::turn(angle))
}

fn tick(size: f64) -> Path {
    vec![Seg::Move([-0.5 * size, 0.0]), Seg::Line([-0.12 * size, -0.42 * size]), Seg::Line([0.5 * size, 0.48 * size])]
}

/// An arrow pointing right, its shaft `shaft` thick and its head `head` across.
fn arrow(shaft: f64, head: f64) -> Path {
    let (s, h) = (shaft / 2.0, head / 2.0);
    ring(&[[-0.42, s], [0.42 - h, s], [0.42 - h, h], [0.42, 0.0], [0.42 - h, -h], [0.42 - h, -s], [-0.42, -s]])
}

/// A line's arrowhead, pointing right.
fn head() -> Path {
    ring(&[[0.4, 0.0], [-0.4, 0.25], [-0.4, -0.25]])
}

/// A north arrow: a slim split head over a shaft's foot.
fn north() -> Vec<Part> {
    vec![
        Part::Fill(ring(&[[0.0, 0.5], [0.0, -0.3], [-0.22, -0.5]])),
        Part::Line(ring(&[[0.0, 0.5], [0.22, -0.5], [0.0, -0.3], [-0.22, -0.5]]), 0.02),
    ]
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_character_is_a_shape_within_its_em() {
        for font in
            ["ESRI Default Marker", "ESRI Arrowhead", "ESRI North", "Wingdings", "Wingdings 2", "Wingdings 3", "Webdings", "Odd Symbols"]
        {
            for code in (0..300).chain(0xF000..0xF100) {
                let (parts, _) = shape(font, code);
                assert!(!parts.is_empty());
                for p in &parts {
                    let (Part::Fill(p) | Part::Line(p, _)) = p;
                    let b = bounds(p).unwrap();
                    assert!(b.0.iter().all(|v| v.abs() <= 0.501), "{font} {code}: {b:?}");
                }
            }
        }
        assert!(shape("Wingdings", 0xF06C).1 && !shape("Odd Symbols", 40).1);
        assert!(is_symbol_font("Webdings", 99) && !is_symbol_font("Arial Black", 99) && !is_symbol_font("", 65));
    }
}
