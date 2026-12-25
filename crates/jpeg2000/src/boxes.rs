//! JP2 boxes (T.800 Annex I), GeoJP2's `uuid` box and GMLJP2's `asoc` tree.

use crate::image::{Boxes, Channel, ChannelKind, Colourspace, Mapping, Palette};
use crate::read::{Cur, need};
use crate::{Error, Result, Source};

/// A box bigger than this is skipped with a note rather than held in memory.
const BOX_LIMIT: u64 = 64 << 20;
/// More boxes than this at one level is a damaged or hostile file.
const BOX_COUNT: usize = 10_000;
const HINT: u64 = 64 << 10;
const GEOJP2: [u8; 16] = [0xb1, 0x4b, 0xf8, 0xbd, 0x08, 0x3d, 0x4b, 0x43, 0xa5, 0xae, 0x8c, 0xd7, 0xd5, 0xa6, 0xce, 0x03];

/// Where the codestream is, and what the boxes say.
#[derive(Default)]
pub(crate) struct Container {
    pub start: u64,
    pub end: Option<u64>,
    pub boxes: Boxes,
    pub notes: Vec<String>,
    /// Height, width and components as the `ihdr` box has them.
    pub size: Option<(u32, u32, u16)>,
}

struct Head {
    kind: [u8; 4],
    body: u64,
    end: Option<u64>,
}

fn head(src: &dyn Source, at: u64, hint: u64) -> Result<Head> {
    let bytes = need(src, at, 8, hint)?;
    let mut c = Cur::new(&bytes);
    let len = u64::from(c.u32()?);
    let mut kind = [0; 4];
    kind.copy_from_slice(c.take(4)?);
    let (body, end) = match len {
        0 => (at + 8, src.len()),
        1 => {
            let long = need(src, at + 8, 8, hint)?;
            let len = Cur::new(&long).uint(8)?;
            if len < 16 {
                return Err(Error::Format("a JP2 box is shorter than its header".into()));
            }
            (at + 16, Some(at.saturating_add(len)))
        }
        2..=7 => return Err(Error::Format("a JP2 box is shorter than its header".into())),
        _ => (at + 8, Some(at.saturating_add(len))),
    };
    Ok(Head { kind, body, end })
}

/// Finds the codestream and reads the boxes around it.
pub(crate) fn read(src: &dyn Source) -> Result<Container> {
    let start = need(src, 0, 12, HINT)?;
    if start.starts_with(&[0xff, 0x4f, 0xff, 0x51]) {
        return Ok(Container { end: src.len(), ..Container::default() });
    }
    if start.get(4..12) != Some(b"jP  \r\n\x87\n".as_slice()) {
        return Err(Error::Format("this is neither a JP2 file nor a JPEG 2000 codestream".into()));
    }
    let mut out = Container::default();
    let mut found = false;
    let (mut kind_box, mut header_box) = (false, false);
    let mut at = 0u64;
    for _ in 0..BOX_COUNT {
        if src.len().is_some_and(|len| at >= len) {
            break;
        }
        // Past the codestream only a georeference is worth another round trip.
        if found && (out.boxes.geojp2.is_some() || out.boxes.gmljp2.is_some()) {
            break;
        }
        let head = match head(src, at, HINT) {
            Ok(head) => head,
            Err(e @ (Error::Missing { .. } | Error::Cancelled)) => return Err(e),
            // Bytes after the codestream that aren't a box.
            Err(_) if found => break,
            Err(e) => return Err(e),
        };
        kind_box |= &head.kind == b"ftyp";
        header_box |= &head.kind == b"jp2h";
        if &head.kind == b"jp2c" {
            if !found {
                found = true;
                out.start = head.body;
                out.end = head.end;
            }
        } else if matches!(&head.kind, b"jp2h" | b"uuid" | b"asoc" | b"xml ") {
            let len = head.end.map_or(u64::MAX, |end| end.saturating_sub(head.body));
            if len > BOX_LIMIT {
                out.notes.push(format!("a {len} byte {} box was skipped", name(&head.kind)));
            } else {
                match need(src, head.body, len as usize, HINT) {
                    Ok(body) => top(&head.kind, &body, &mut out),
                    Err(Error::Truncated { .. }) if found => {
                        out.notes.push(format!("the {} box is cut off", name(&head.kind)));
                        break;
                    }
                    Err(e) => return Err(e),
                }
            }
        }
        match head.end {
            Some(end) if end > at => at = end,
            _ => break,
        }
    }
    if !found {
        return Err(Error::Format("the JP2 file holds no codestream".into()));
    }
    // The codestream is enough to decode; without these boxes the file isn't a proper JP2.
    if !kind_box {
        out.notes.push("the JP2 file has no file type (ftyp) box".into());
    }
    if !header_box {
        out.notes.push("the JP2 file has no header (jp2h) box, so its colours are not described".into());
    } else if out.size.is_none() {
        out.notes.push("the JP2 header has no usable image header (ihdr) box".into());
    } else if out.boxes.colourspace.is_none() && !out.notes.iter().any(|n| n.contains("colour specification")) {
        out.notes.push("the JP2 header doesn't name a colour space".into());
    }
    Ok(out)
}

fn name(kind: &[u8; 4]) -> String {
    String::from_utf8_lossy(kind).trim().to_string()
}

fn top(kind: &[u8; 4], body: &[u8], out: &mut Container) {
    match kind {
        b"jp2h" => {
            let mut colr_unknown = false;
            for (kind, body) in children(body) {
                if let Err(e) = header(&kind, body, out, &mut colr_unknown) {
                    out.notes.push(format!("the {} box was ignored: {e}", name(&kind)));
                }
            }
            if colr_unknown && out.boxes.colourspace.is_none() {
                out.notes.push("the colour specification uses a method this reader doesn't know".into());
            }
        }
        b"uuid" => {
            if let Some((id, rest)) = body.split_at_checked(16)
                && id == GEOJP2
                && out.boxes.geojp2.is_none()
            {
                out.boxes.geojp2 = Some(rest.to_vec());
            }
        }
        b"xml " => out.boxes.xml.push(text(body)),
        _ => gml(body, &mut out.boxes, 0),
    }
}

/// The boxes inside a superbox; stops at the first damaged one.
fn children(mut data: &[u8]) -> Vec<([u8; 4], &[u8])> {
    let mut out = Vec::new();
    while out.len() < BOX_COUNT {
        let mut c = Cur::new(data);
        let (Ok(len), Ok(kind)) = (c.u32(), c.take(4)) else { break };
        let (header, len) = match len {
            0 => (8, data.len()),
            1 => match c.uint(8) {
                Ok(len) => (16, usize::try_from(len).unwrap_or(usize::MAX)),
                Err(_) => break,
            },
            len => (8, len as usize),
        };
        let (Some(body), Ok(kind)) = (data.get(header..len), <[u8; 4]>::try_from(kind)) else { break };
        out.push((kind, body));
        data = data.get(len..).unwrap_or_default();
    }
    out
}

fn text(body: &[u8]) -> String {
    let body = body.strip_prefix(b"\xef\xbb\xbf").unwrap_or(body);
    String::from_utf8_lossy(body).trim_end_matches('\0').to_string()
}

/// GMLJP2: `asoc(lbl "gml.data", asoc(lbl "gml.root-instance", xml))`.
fn gml(body: &[u8], boxes: &mut Boxes, depth: usize) {
    if depth > 8 {
        return;
    }
    let kids = children(body);
    let label = kids.iter().find(|(k, _)| k == b"lbl ").map(|(_, b)| text(b));
    for (kind, body) in &kids {
        match kind {
            b"asoc" => gml(body, boxes, depth + 1),
            b"xml " if label.as_deref() == Some("gml.root-instance") && boxes.gmljp2.is_none() => {
                boxes.gmljp2 = Some(text(body));
            }
            b"xml " => boxes.xml.push(text(body)),
            _ => {}
        }
    }
}

fn header(kind: &[u8; 4], body: &[u8], out: &mut Container, colr_unknown: &mut bool) -> Result<()> {
    let mut c = Cur::new(body);
    let boxes = &mut out.boxes;
    match kind {
        b"colr" => {
            let method = c.u8()?;
            c.take(2)?;
            let space = match method {
                1 => match c.u32()? {
                    16 => Colourspace::Srgb,
                    17 => Colourspace::Grey,
                    18 => Colourspace::Sycc,
                    other => Colourspace::Enumerated(other),
                },
                2 | 3 => Colourspace::Icc(c.data.to_vec()),
                _ => {
                    *colr_unknown = true;
                    return Ok(());
                }
            };
            if boxes.colourspace.is_none() {
                boxes.colourspace = Some(space);
            }
        }
        b"pclr" => {
            let entries = usize::from(c.u16()?);
            let columns = usize::from(c.u8()?);
            if entries == 0 || entries > 1024 || columns == 0 {
                return Err(Error::Format("the palette has no entries or more than 1,024".into()));
            }
            let columns: Vec<(u8, bool)> = c.take(columns)?.iter().map(|b| ((b & 0x7f) + 1, b & 0x80 != 0)).collect();
            let mut table = Vec::with_capacity(entries);
            for _ in 0..entries {
                let mut row = Vec::with_capacity(columns.len());
                for &(bits, signed) in &columns {
                    if bits > 38 {
                        return Err(Error::Format("a palette column has more than 38 bits".into()));
                    }
                    let raw = c.uint(usize::from(bits).div_ceil(8))? as i64;
                    let shift = 64 - u32::from(bits);
                    row.push(if signed { (raw << shift) >> shift } else { raw });
                }
                table.push(row);
            }
            boxes.palette = Some(Palette { columns, entries: table });
        }
        b"cmap" => {
            while !c.is_empty() {
                let component = c.u16()?;
                let kind = c.u8()?;
                let column = c.u8()?;
                boxes.mapping.push(Mapping { component, palette_column: (kind == 1).then_some(column) });
            }
        }
        b"cdef" => {
            for _ in 0..c.u16()? {
                let index = c.u16()?;
                let kind = match c.u16()? {
                    0 => ChannelKind::Colour,
                    1 => ChannelKind::Opacity,
                    2 => ChannelKind::PremultipliedOpacity,
                    other => ChannelKind::Other(other),
                };
                boxes.channels.push(Channel { index, kind, association: c.u16()? });
            }
        }
        b"ihdr" => {
            out.size = Some((c.u32()?, c.u32()?, c.u16()?));
        }
        // `bpcc` repeats what the codestream's SIZ marker says, which is what decodes.
        _ => {}
    }
    Ok(())
}
