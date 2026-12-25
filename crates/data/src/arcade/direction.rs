//! `ConvertDirection`: angles measured from north, south or east or within a quadrant, in degrees,
//! radians, gradians or degrees, minutes and seconds
//! (<https://developers.arcgis.com/arcade/function-reference/geometry_functions/#convertdirection>).

use super::format::half_up;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Angle {
    Degrees,
    Dms,
    Radians,
    Gradians,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum From {
    North,
    South,
    /// Counter-clockwise from east.
    Polar,
    Quadrant,
}

/// A number, or a letter of a quadrant.
#[derive(Clone, Debug, PartialEq)]
pub(super) enum Item {
    Number(f64),
    Letter(char),
}

pub(super) fn angle(name: &str) -> Result<Angle, String> {
    Ok(match name.to_ascii_lowercase().as_str() {
        "degrees" => Angle::Degrees,
        "dms" => Angle::Dms,
        "radians" => Angle::Radians,
        "gradians" | "gons" => Angle::Gradians,
        _ => return Err(format!("'{name}' is not a kind of angle")),
    })
}

pub(super) fn from(name: &str) -> Result<From, String> {
    Ok(match name.to_ascii_lowercase().as_str() {
        "north" => From::North,
        "south" => From::South,
        "polar" => From::Polar,
        "quadrant" => From::Quadrant,
        _ => return Err(format!("'{name}' is not a kind of direction")),
    })
}

/// The numbers and quadrant letters of a text (`N 25-30-00 E`).
pub(super) fn items(text: &str) -> Vec<Item> {
    let mut out = Vec::new();
    let mut number = String::new();
    let mut letters = String::new();
    for c in text.chars().chain([' ']) {
        if c.is_ascii_digit() || c == '.' {
            number.push(c);
        } else if let Ok(n) = std::mem::take(&mut number).parse() {
            out.push(Item::Number(n));
        }
        if c.is_ascii_alphabetic() {
            letters.push(c);
        } else if let Some(c) = std::mem::take(&mut letters).chars().next() {
            out.push(Item::Letter(c));
        }
    }
    // A sign before all of it.
    if let (true, Some(Item::Number(n))) = (text.trim_start().starts_with('-'), out.first_mut()) {
        *n = -*n;
    }
    out
}

/// The direction in degrees clockwise from north.
pub(super) fn read(items: &[Item], unit: Angle, from: From) -> Result<f64, String> {
    let numbers: Vec<f64> = items.iter().filter_map(|i| if let Item::Number(n) = i { Some(*n) } else { None }).collect();
    let letters: Vec<char> =
        items.iter().filter_map(|i| if let Item::Letter(c) = i { Some(c.to_ascii_uppercase()) } else { None }).collect();
    let bad = || Err("the direction doesn't fit its angleType and directionType".to_string());
    let degrees = match (unit, numbers.as_slice()) {
        (Angle::Degrees, [n]) => *n,
        (Angle::Radians, [n]) => n.to_degrees(),
        (Angle::Gradians, [n]) => n * 0.9,
        (Angle::Dms, [d, m, s]) => {
            let size = d.abs() + m / 60.0 + s / 3600.0;
            if d.is_sign_negative() { -size } else { size }
        }
        _ => return bad(),
    };
    if !degrees.is_finite() {
        return bad();
    }
    let north = match (from, letters.as_slice()) {
        (From::North, []) => degrees,
        (From::South, []) => degrees + 180.0,
        (From::Polar, []) => 90.0 - degrees,
        (From::Quadrant, ['N', 'E']) => degrees,
        (From::Quadrant, ['S', 'E']) => 180.0 - degrees,
        (From::Quadrant, ['S', 'W']) => 180.0 + degrees,
        (From::Quadrant, ['N', 'W']) => 360.0 - degrees,
        _ => return bad(),
    };
    Ok(around(north, 360.0))
}

/// `n` brought into `0..full`.
fn around(n: f64, full: f64) -> f64 {
    let n = n.rem_euclid(full);
    if n >= full { 0.0 } else { n }
}

/// The angle `from` its zero, and for a quadrant its letters.
fn measured(north: f64, from: From) -> (f64, Option<(char, char)>) {
    match from {
        From::North => (north, None),
        From::South => (around(north + 180.0, 360.0), None),
        From::Polar => (around(90.0 - north, 360.0), None),
        From::Quadrant if north <= 90.0 => (north, Some(('N', 'E'))),
        From::Quadrant if north <= 180.0 => (180.0 - north, Some(('S', 'E'))),
        From::Quadrant if north < 270.0 => (north - 180.0, Some(('S', 'W'))),
        From::Quadrant => (360.0 - north, Some(('N', 'W'))),
    }
}

/// The value: one number, or a list where it has several parts.
pub(super) fn value(north: f64, unit: Angle, from: From) -> Vec<Item> {
    let (degrees, letters) = measured(north, from);
    let mut out: Vec<Item> = letters.iter().map(|l| Item::Letter(l.0)).collect();
    match unit {
        Angle::Degrees => out.push(Item::Number(tidy(degrees))),
        Angle::Radians => out.push(Item::Number(degrees.to_radians())),
        Angle::Gradians => out.push(Item::Number(tidy(degrees / 0.9))),
        Angle::Dms => out.extend(dms(degrees, 3600.0 * 1e6, letters.is_none()).map(Item::Number)),
    }
    out.extend(letters.iter().map(|l| Item::Letter(l.1)));
    out
}

/// Without what turning it about left in the last places.
fn tidy(n: f64) -> f64 {
    half_up(n * 1e11) / 1e11
}

/// Degrees, minutes and seconds of an angle rounded to one part in `steps` of a degree.
fn dms(degrees: f64, steps: f64, wraps: bool) -> [f64; 3] {
    let mut n = half_up(degrees * steps);
    if wraps && n >= 360.0 * steps {
        n = 0.0;
    }
    let whole = (n / steps).floor();
    let left = n - whole * steps;
    let minutes = (left * 60.0 / steps).floor();
    [whole, minutes, (left * 60.0 / steps - minutes) * 60.0]
}

enum Token<'a> {
    Text(&'a str),
    /// A letter, how many digits at least, and its decimals.
    Number(char, usize, usize),
    Name(char),
}

fn tokens(format: &str) -> Vec<Token<'_>> {
    let mut out = Vec::new();
    let mut rest = format;
    while let Some(c) = rest.chars().next() {
        if c == '['
            && let Some((text, after)) = rest.get(1..).and_then(|r| r.split_once(']'))
        {
            out.push(Token::Text(text));
            rest = after;
            continue;
        }
        let run = |t: &str| t.chars().take_while(|x| *x == c).count();
        let took = match c {
            'D' | 'R' | 'G' | 'd' | 'm' | 's' => {
                let whole = run(rest);
                let places = rest.get(whole..).and_then(|r| r.strip_prefix('.')).map_or(0, run);
                out.push(Token::Number(c, whole.min(30), places.min(15)));
                whole + if places > 0 { places + 1 } else { 0 }
            }
            'P' | 'p' | 'B' | 'b' => {
                out.push(Token::Name(c));
                1
            }
            c => {
                out.push(Token::Text(rest.get(..c.len_utf8()).unwrap_or_default()));
                c.len_utf8()
            }
        };
        rest = rest.get(took..).unwrap_or_default();
    }
    out
}

/// The text by a format such as `dd° mm' ss.s"` or `p DD.D b`.
pub(super) fn text(north: f64, from: From, format: &str) -> String {
    let (degrees, letters) = measured(north, from);
    let tokens = tokens(format);
    // The smallest part written is the one that rounds; the others carry from it.
    let decimals =
        |c: char| tokens.iter().filter_map(|t| if let Token::Number(x, _, p) = t { (*x == c).then_some(*p) } else { None }).max();
    let ten = |p: usize| 10f64.powi(p as i32);
    let steps = match (decimals('s'), decimals('m'), decimals('d')) {
        (Some(p), ..) => 3600.0 * ten(p),
        (_, Some(p), _) => 60.0 * ten(p),
        (.., p) => ten(p.unwrap_or(0)),
    };
    let wraps = letters.is_none();
    let [d, m, s] = dms(degrees, steps, wraps);
    let mut out = String::new();
    for t in &tokens {
        match t {
            Token::Text(t) => out.push_str(t),
            Token::Number(c, whole, places) => {
                let (n, full) = match c {
                    'D' => (degrees, 360.0),
                    'R' => (degrees.to_radians(), std::f64::consts::TAU),
                    'G' => (degrees / 0.9, 400.0),
                    'd' => (d, f64::INFINITY),
                    'm' if decimals('s').is_none() => (m + s / 60.0, f64::INFINITY),
                    'm' => (m, f64::INFINITY),
                    _ => (s, f64::INFINITY),
                };
                let mut n = half_up(tidy(n) * ten(*places)) / ten(*places);
                if wraps && n >= full {
                    n = 0.0;
                }
                let width = whole + if *places > 0 { places + 1 } else { 0 };
                out.push_str(&format!("{n:0width$.places$}"));
            }
            Token::Name(c) => {
                let Some((ns, ew)) = letters else { continue };
                let letter = if matches!(c, 'P' | 'p') { ns } else { ew };
                if c.is_ascii_uppercase() {
                    out.push_str(match letter {
                        'N' => "North",
                        'S' => "South",
                        'E' => "East",
                        _ => "West",
                    });
                } else {
                    out.push(letter);
                }
            }
        }
    }
    out
}
