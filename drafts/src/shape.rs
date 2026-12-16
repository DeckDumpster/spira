//! The format, pixel size and declared density of an image, read from its header.

#[derive(Debug, PartialEq, Eq)]
pub struct Shape {
    pub extension: &'static str,
    pub width: u32,
    pub height: u32,
    pub density: u32,
}

/// Pixels per point from a declared resolution: 72 and 96 dpi are 1, 144 is 2.
fn density_of(dpi: f64) -> u32 {
    ((dpi / 72.0).floor() as u32).max(1)
}

fn be32(b: &[u8], at: usize) -> Option<u32> {
    Some(u32::from_be_bytes(b.get(at..at + 4)?.try_into().ok()?))
}

fn be16(b: &[u8], at: usize) -> Option<u16> {
    Some(u16::from_be_bytes(b.get(at..at + 2)?.try_into().ok()?))
}

pub fn shape(b: &[u8]) -> Option<Shape> {
    if b.starts_with(b"\x89PNG\r\n\x1a\n") {
        return png(b);
    }
    if b.starts_with(&[0xFF, 0xD8]) {
        return jpeg(b);
    }
    if b.starts_with(b"RIFF") && b.get(8..12) == Some(b"WEBP") {
        return webp(b);
    }
    if b.starts_with(b"GIF8") {
        let side = |at: usize| Some(u16::from_le_bytes(b.get(at..at + 2)?.try_into().ok()?));
        return Some(Shape {
            extension: "gif",
            width: side(6)?.into(),
            height: side(8)?.into(),
            density: 1,
        });
    }
    None
}

fn webp(b: &[u8]) -> Option<Shape> {
    let le = |at: usize, len: usize| {
        b.get(at..at + len)
            .map(|s| s.iter().rev().fold(0u32, |n, x| (n << 8) | u32::from(*x)))
    };
    let (width, height) = match b.get(12..16)? {
        b"VP8 " => (le(26, 2)? & 0x3FFF, le(28, 2)? & 0x3FFF),
        b"VP8L" => {
            let both = le(21, 4)?;
            ((both & 0x3FFF) + 1, ((both >> 14) & 0x3FFF) + 1)
        }
        b"VP8X" => (le(24, 3)? + 1, le(27, 3)? + 1),
        _ => return None,
    };
    Some(Shape {
        extension: "webp",
        width,
        height,
        density: 1,
    })
}

fn png(b: &[u8]) -> Option<Shape> {
    let mut density = 1;
    let mut at = 8;
    while let (Some(len), Some(kind)) = (be32(b, at), b.get(at + 4..at + 8)) {
        if kind == b"IDAT" {
            break;
        }
        // Unit 1 is pixels per metre.
        if kind == b"pHYs" && b.get(at + 16) == Some(&1) {
            density = density_of(f64::from(be32(b, at + 8)?) * 0.0254 + 0.5);
        }
        at = at.checked_add(12 + len as usize)?;
    }
    Some(Shape {
        extension: "png",
        width: be32(b, 16)?,
        height: be32(b, 20)?,
        density,
    })
}

/// The density a JFIF segment at `at` declares: unit 1 is dots per inch, 2 per centimetre.
fn jfif_density(b: &[u8], at: usize) -> Option<u32> {
    let x = f64::from(be16(b, at + 12)?);
    match b.get(at + 11)? {
        1 => Some(density_of(x)),
        2 => Some(density_of(x * 2.54)),
        _ => None,
    }
}

fn jpeg(b: &[u8]) -> Option<Shape> {
    let (mut at, mut density) = (2, 1);
    while b.get(at) == Some(&0xFF) {
        let marker = *b.get(at + 1)?;
        if marker == 0xE0 && b.get(at + 4..at + 9) == Some(b"JFIF\0") {
            density = jfif_density(b, at).unwrap_or(density);
        }
        if matches!(marker, 0xC0..=0xC3) {
            return Some(Shape {
                extension: "jpg",
                width: be16(b, at + 7)?.into(),
                height: be16(b, at + 5)?.into(),
                density,
            });
        }
        at += 2 + usize::from(be16(b, at + 2)?);
    }
    None
}

#[cfg(test)]
mod tests {
    use super::shape;

    fn size(bytes: &[u8]) -> Option<(u32, u32)> {
        shape(bytes).map(|s| (s.width, s.height))
    }

    /// A WebP of chunk `kind` whose bytes from offset 20 are `data`.
    fn webp(kind: &[u8], data: &[u8]) -> Vec<u8> {
        [b"RIFF\0\0\0\0WEBP".as_slice(), kind, &[0; 4], data].concat()
    }

    #[test_id(t2wy663)]
    #[test]
    fn each_format_gives_its_width_and_its_height() {
        let png = [
            b"\x89PNG\r\n\x1a\n\0\0\0\x0dIHDR".as_slice(),
            &[0, 0, 3, 12, 0, 0, 6, 153, 8, 2, 0, 0, 0],
        ]
        .concat();
        let jpeg = [0xFF, 0xD8, 0xFF, 0xC0, 0, 17, 8, 6, 153, 3, 12];
        let gif = *b"GIF89a\x0c\x03\x99\x06";
        let lossy = webp(b"VP8 ", &[0, 0, 0, 0x9D, 1, 0x2A, 12, 3, 153, 6]);
        let bits: u32 = 779 | (1688 << 14);
        let lossless = webp(b"VP8L", &[&[0x2F][..], &bits.to_le_bytes()].concat());
        let extended = webp(b"VP8X", &[0, 0, 0, 0, 11, 3, 0, 152, 6, 0]);
        for bytes in [&png[..], &jpeg, &gif, &lossy, &lossless, &extended] {
            assert_eq!(size(bytes), Some((780, 1689)), "{bytes:?}");
        }
    }
}
