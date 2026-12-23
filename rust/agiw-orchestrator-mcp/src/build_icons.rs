use crate::json::float_repr;
use std::fmt;

pub struct Glyph {
    pub width: f64,
    pub height: f64,
    pub d: String,
}

#[derive(Clone, Copy, Debug)]
pub enum Number {
    Int(i64),
    Float(f64),
}

impl fmt::Display for Number {
    // brand/build-icons.py: def svg(size, body, title)
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match *self {
            Self::Int(n) => n.fmt(f),
            Self::Float(n) if n.is_nan() => f.write_str("nan"),
            Self::Float(n) if n.is_infinite() || f.precision().is_some() => n.fmt(f),
            Self::Float(n) => f.write_str(&float_repr(n)),
        }
    }
}

// brand/build-icons.py: def letters(glyph, cx, cy, width, fill)
pub fn letters(glyph: &Glyph, cx: f64, cy: f64, width: f64, fill: &str) -> String {
    let scale = width / glyph.width;
    let x = Number::Float(cx - width / 2.0);
    let y = Number::Float(cy - glyph.height * scale / 2.0);
    let s = Number::Float(scale);
    format!(
        r#"<path transform="translate({x:.3} {y:.3}) scale({s:.6})" fill="{fill}" d="{}"/>"#,
        glyph.d
    )
}

// brand/build-icons.py: def svg(size, body, title)
pub fn svg(size: (Number, Number), body: &str, title: &str) -> String {
    let (width, height) = size;
    format!(
        r#"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 {width} {height}" role="img" aria-label="{title}">
<title>{title}</title>
{body}
</svg>
"#
    )
}

// brand/build-icons.py: def square(g, size, ratio, tile=INK, letter=PAPER, frame=None)
pub fn square(
    g: &Glyph,
    size: Number,
    ratio: f64,
    tile: &str,
    letter: &str,
    frame: Option<&str>,
) -> String {
    let side = match size {
        Number::Int(n) => n as f64,
        Number::Float(n) => n,
    };
    let mut body = format!(r#"<rect width="{size}" height="{size}" fill="{tile}"/>"#);
    if matches!(frame, Some("solid" | "dashed" | "edge")) {
        let w = side / 16.0;
        let inset = Number::Float(w / 2.0);
        let span = Number::Float(side - w);
        let stroke = Number::Float(w);
        body.push_str(&format!(
            r#"<rect x="{inset}" y="{inset}" width="{span}" height="{span}" fill="none" stroke="{letter}" stroke-width="{stroke:.3}""#
        ));
        if frame == Some("dashed") {
            let dash = Number::Float(2.0 * w);
            body.push_str(&format!(r#" stroke-dasharray="{dash:.3} {dash:.3}""#));
        }
        body.push_str("/>");
    }
    body.push_str(&letters(g, side / 2.0, side / 2.0, side * ratio, letter));
    svg((size, size), &body, "AGIW")
}

type Image = (u32, u32, Vec<Vec<u8>>);
type Inflate<'a> = dyn Fn(&[u8]) -> Result<Vec<u8>, String> + 'a;
pub(crate) const MAX_BYTES: usize = 16 * 1024 * 1024;
const MAX_SIDE: u32 = 4096;

// brand/build-icons.py: def rgba(png)
fn chunk<'a>(data: &mut &'a [u8]) -> Result<(&'a [u8; 4], &'a [u8]), String> {
    let (length, rest) = data
        .split_first_chunk::<4>()
        .ok_or("truncated PNG length")?;
    let (kind, rest) = rest.split_first_chunk::<4>().ok_or("truncated PNG type")?;
    let (payload, rest) = rest
        .split_at_checked(u32::from_be_bytes(*length) as usize)
        .ok_or("truncated PNG chunk")?;
    let (checksum, rest) = rest.split_first_chunk::<4>().ok_or("truncated PNG CRC")?;
    let mut crc = u32::MAX;
    for &byte in kind.iter().chain(payload) {
        crc ^= u32::from(byte);
        for _ in 0..8 {
            crc = (crc >> 1) ^ if crc & 1 == 0 { 0 } else { 0xedb8_8320 };
        }
    }
    if !crc != u32::from_be_bytes(*checksum) {
        return Err("invalid PNG CRC".into());
    }
    *data = rest;
    Ok((kind, payload))
}

// brand/build-icons.py: def rgba(png)
fn image_data(mut data: &[u8]) -> Result<Vec<u8>, String> {
    let mut idat = Vec::new();
    let mut started = false;
    let mut finished = false;
    let mut palette = false;
    loop {
        let (kind, payload) = chunk(&mut data)?;
        match kind {
            b"IDAT" if !finished => {
                started = true;
                idat.extend_from_slice(payload);
            }
            b"IEND" if payload.is_empty() && data.is_empty() && !idat.is_empty() => {
                return Ok(idat)
            }
            b"PLTE"
                if !started
                    && !palette
                    && (3..=768).contains(&payload.len())
                    && payload.len() % 3 == 0 =>
            {
                palette = true;
            }
            _ if kind[0].is_ascii_lowercase() && kind.iter().all(u8::is_ascii_alphabetic) => {
                finished = started;
            }
            _ => return Err("invalid or unsupported PNG chunk".into()),
        }
    }
}

// brand/build-icons.py: def rgba(png)
fn paeth(left: u8, up: u8, corner: u8) -> u8 {
    let p = i32::from(left) + i32::from(up) - i32::from(corner);
    let a = (p - i32::from(left)).abs();
    let b = (p - i32::from(up)).abs();
    let c = (p - i32::from(corner)).abs();
    if a <= b && a <= c {
        left
    } else if b <= c {
        up
    } else {
        corner
    }
}

// brand/build-icons.py: def rgba(png)
fn dimensions(width: u32, height: u32) -> Result<(), String> {
    if !(1..=MAX_SIDE).contains(&width)
        || !(1..=MAX_SIDE).contains(&height)
        || width * height > MAX_BYTES as u32 / 4
    {
        return Err("invalid or oversized icon dimensions".into());
    }
    Ok(())
}

// brand/build-icons.py: def rgba(png)
pub fn rgba(data: &[u8], name: &str, inflate: &Inflate<'_>) -> Result<Image, String> {
    rgba_limited(data, name, |idat, _| inflate(idat))
}

// brand/build-icons.py: def rgba(png)
pub(crate) fn rgba_limited(
    data: &[u8],
    name: &str,
    inflate: impl FnOnce(&[u8], usize) -> Result<Vec<u8>, String>,
) -> Result<Image, String> {
    if data.len() > MAX_BYTES {
        return Err("oversized PNG".into());
    }
    let mut data = data
        .strip_prefix(b"\x89PNG\r\n\x1a\n")
        .ok_or("invalid PNG signature")?;
    let (kind, header) = chunk(&mut data)?;
    if kind != b"IHDR" || header.len() != 13 {
        return Err("invalid PNG header".into());
    }
    let width = u32::from_be_bytes(header[..4].try_into().map_err(|_| "invalid PNG width")?);
    let height = u32::from_be_bytes(header[4..8].try_into().map_err(|_| "invalid PNG height")?);
    if header[8] != 8 || !matches!(header[9], 2 | 6) || header[12] != 0 {
        return Err(format!(
            "{name}: expected 8-bit RGB or RGBA, not interlaced"
        ));
    }
    if header[10] != 0 || header[11] != 0 {
        return Err("unsupported PNG compression or filter method".into());
    }
    dimensions(width, height)?;
    let channels = if header[9] == 6 { 4 } else { 3 };
    let stride = width as usize * channels;
    let row_size = stride.checked_add(1).ok_or("oversized PNG stride")?;
    let limit = row_size
        .checked_mul(height as usize)
        .filter(|&n| n <= MAX_BYTES + MAX_SIDE as usize)
        .ok_or("oversized PNG scanlines")?;
    let mut raw = inflate(&image_data(data)?, limit)?;
    if raw.len() != limit {
        return Err("incorrect PNG scanline length".into());
    }
    let mut rows = Vec::with_capacity(height as usize);
    let mut prior: &[u8] = &[];
    for scanline in raw.chunks_exact_mut(row_size) {
        let (filter, line) = scanline.split_first_mut().ok_or("missing PNG filter")?;
        for i in 0..line.len() {
            let left = if i >= channels { line[i - channels] } else { 0 };
            let up = prior.get(i).copied().unwrap_or(0);
            let corner = i
                .checked_sub(channels)
                .and_then(|j| prior.get(j))
                .copied()
                .unwrap_or(0);
            let prediction = match *filter {
                0 => 0,
                1 => left,
                2 => up,
                3 => ((u16::from(left) + u16::from(up)) / 2) as u8,
                4 => paeth(left, up, corner),
                _ => return Err("invalid PNG row filter".into()),
            };
            line[i] = line[i].wrapping_add(prediction);
        }
        let mut row = Vec::with_capacity(width as usize * 4);
        if channels == 4 {
            row.extend_from_slice(line);
        } else {
            for rgb in line.as_chunks::<3>().0 {
                row.extend_from_slice(rgb);
                row.push(255);
            }
        }
        rows.push(row);
        prior = line;
    }
    Ok((width, height, rows))
}

// brand/build-icons.py: def ico(pngs, out)
fn bitmap_size(w: u32, h: u32) -> u32 {
    (w + w.div_ceil(32)) * 4 * h
}

// brand/build-icons.py: def ico(pngs, out)
pub fn ico(pngs: &[Image]) -> Result<Vec<u8>, String> {
    let count = u16::try_from(pngs.len()).map_err(|_| "too many ICO entries")?;
    let mut offset = 6 + 16 * u32::from(count);
    let mut out = Vec::with_capacity(offset as usize);
    out.extend_from_slice(&[0, 0, 1, 0]);
    out.extend_from_slice(&count.to_le_bytes());
    for (w, h, rows) in pngs {
        dimensions(*w, *h)?;
        if rows.len() != *h as usize || rows.iter().any(|row| row.len() != *w as usize * 4) {
            return Err("incorrect ICO row count or length".into());
        }
        let size = 40 + bitmap_size(*w, *h);
        out.extend_from_slice(&[*w as u8, *h as u8, 0, 0, 1, 0, 32, 0]);
        out.extend_from_slice(&size.to_le_bytes());
        out.extend_from_slice(&offset.to_le_bytes());
        offset += size;
        if offset as usize > MAX_BYTES {
            return Err("oversized ICO".into());
        }
    }
    out.try_reserve_exact(offset as usize - out.len())
        .map_err(|_| "cannot allocate ICO")?;
    for (w, h, rows) in pngs {
        let size = bitmap_size(*w, *h);
        out.extend_from_slice(&40u32.to_le_bytes());
        out.extend_from_slice(&w.to_le_bytes());
        out.extend_from_slice(&(h * 2).to_le_bytes());
        out.extend_from_slice(&[1, 0, 32, 0, 0, 0, 0, 0]);
        out.extend_from_slice(&size.to_le_bytes());
        out.extend_from_slice(&[0; 16]);
        let end = out.len() + size as usize;
        for row in rows.iter().rev() {
            for &[red, green, blue, alpha] in row.as_chunks::<4>().0 {
                out.extend_from_slice(&[blue, green, red, alpha]);
            }
        }
        out.resize(end, 0);
    }
    Ok(out)
}
