//! A replay's pictures and fonts as roll keeps them (docs/previews.md, "Its pictures and fonts,
//! from roll"): what a preview's service answered, read as untrusted bytes. Nothing here decodes
//! one: a picture or a font is told by its own header and checked whole by the lengths it states
//! (a PNG's last chunk, a WebP's RIFF size, a WOFF's length, an SFNT's tables), so a page that
//! isn't one, or one cut short, is never kept or served. A photo past [`PICTURE_MAX`] is shrunk
//! outside rolld ([`Shrink`], in roll's browsers image): here only its header is read, for the
//! pixels it says it holds, so a decompression bomb is refused before anything decodes it.

/// The most bytes of one picture kept: 99.4% of 644 measured on 34 real sites' home pages
/// (2026-12-09, `~/.cache/rpv/replay-assets`: median 23 KiB, 95th percentile 410 KiB, 99th
/// 715 KiB; 12% were past the 256 KiB a picture was read live at before).
pub const PICTURE_MAX: usize = 1 << 20;
/// The most bytes of one font, the most fonts a recording lists, and the most bytes of its fonts:
/// every one of 228 measured on the same pages fits (median 28 KiB, 90th percentile 72 KiB,
/// largest 379 KiB), and a page that declares the most declares 32 faces, of which a recording
/// keeps only the families the page loaded.
pub const FONT_MAX: usize = 384 << 10;
pub const MAX_FONTS: usize = 24;
pub const FONT_BYTES: usize = 1 << 20;

/// The pictures a replay's player is served: the images it makes `data:` URLs of, and nothing a
/// browser would run or read as a document.
pub const PICTURE_TYPES: &[&str] = &["image/png", "image/jpeg", "image/gif", "image/webp", "image/avif", "image/svg+xml"];

/// Which of a recording's lists an asset is in.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Kind {
    Picture,
    Font,
}

impl Kind {
    /// The most bytes of one.
    pub fn max(self) -> usize {
        match self {
            Kind::Picture => PICTURE_MAX,
            Kind::Font => FONT_MAX,
        }
    }

    /// Its place in a recording, as kept: `p3` is `pictures[3]`, `f0` is `fonts[0]`.
    pub fn slot(self, n: usize) -> String {
        match self {
            Kind::Picture => format!("p{n}"),
            Kind::Font => format!("f{n}"),
        }
    }
}

/// The type a picture or a font is served as, when `body` is one, whole: a picture only when its
/// service said it's an image of a type the player shows (`declared`, its `Content-Type`), served
/// as what its bytes are; a font by its bytes alone (servers call fonts anything, from
/// `application/octet-stream` to `font/ttf`). `None` for anything else.
pub fn served_as(kind: Kind, declared: &str, body: &[u8]) -> Option<&'static str> {
    if body.is_empty() || body.len() > kind.max() {
        return None;
    }
    match kind {
        Kind::Picture => {
            let declared = declared.split(';').next().unwrap_or("").trim().to_ascii_lowercase();
            if !PICTURE_TYPES.contains(&declared.as_str()) {
                return None;
            }
            picture(body)
        }
        Kind::Font => font(body),
    }
}

fn be32(b: &[u8], at: usize) -> Option<usize> {
    b.get(at..at + 4).map(|s| u32::from_be_bytes([s[0], s[1], s[2], s[3]]) as usize)
}

fn le32(b: &[u8], at: usize) -> Option<usize> {
    b.get(at..at + 4).map(|s| u32::from_le_bytes([s[0], s[1], s[2], s[3]]) as usize)
}

fn be16(b: &[u8], at: usize) -> Option<usize> {
    b.get(at..at + 2).map(|s| u16::from_be_bytes([s[0], s[1]]) as usize)
}

/// A whole PNG, JPEG, GIF, WebP, AVIF or SVG: its type.
fn picture(b: &[u8]) -> Option<&'static str> {
    const IEND: &[u8] = b"\0\0\0\0IEND\xae\x42\x60\x82";
    if b.starts_with(b"\x89PNG\r\n\x1a\n") {
        return b.ends_with(IEND).then_some("image/png");
    }
    if b.starts_with(&[0xff, 0xd8, 0xff]) {
        return b.ends_with(&[0xff, 0xd9]).then_some("image/jpeg");
    }
    if b.starts_with(b"GIF87a") || b.starts_with(b"GIF89a") {
        return b.ends_with(b";").then_some("image/gif");
    }
    if b.starts_with(b"RIFF") && b.get(8..12) == Some(b"WEBP") {
        return (le32(b, 4)? + 8 == b.len()).then_some("image/webp");
    }
    if b.get(4..8) == Some(b"ftyp") {
        return avif(b).then_some("image/avif");
    }
    svg(b).then_some("image/svg+xml")
}

/// An AVIF: ISO boxes from its first byte to its last, the first an `ftyp` naming AVIF.
fn avif(b: &[u8]) -> bool {
    let Some(ftyp) = be32(b, 0) else { return false };
    let brands = b.get(8..ftyp.min(b.len())).unwrap_or_default();
    if !brands.chunks(4).any(|c| c == b"avif" || c == b"avis") {
        return false;
    }
    let mut at = 0;
    while at < b.len() {
        let size = match be32(b, at) {
            Some(1) => b.get(at + 8..at + 16).map(|s| u64::from_be_bytes(s.try_into().unwrap_or_default()) as usize),
            Some(0) => Some(b.len() - at),
            n => n,
        };
        match size {
            Some(n) if n >= 8 && at + n <= b.len() => at += n,
            _ => return false,
        }
    }
    true
}

/// An SVG: UTF-8 text with an `<svg` near its start, ending where its root element ends.
fn svg(b: &[u8]) -> bool {
    let Ok(text) = std::str::from_utf8(b) else { return false };
    let start: String = text.chars().take(4096).collect::<String>().to_ascii_lowercase();
    let end = text.trim_end().to_ascii_lowercase();
    start.trim_start_matches('\u{feff}').trim_start().starts_with('<') && start.contains("<svg") && end.ends_with("</svg>")
}

/// A whole WOFF2, WOFF, TrueType, OpenType or collection: its type.
fn font(b: &[u8]) -> Option<&'static str> {
    match b.get(..4)? {
        // WOFF and WOFF2 say their own length.
        b"wOF2" => (be32(b, 8)? == b.len()).then_some("font/woff2"),
        b"wOFF" => (be32(b, 8)? == b.len()).then_some("font/woff"),
        b"ttcf" => {
            let fonts = be32(b, 8)?;
            (1..=64).contains(&fonts).then_some(())?;
            (0..fonts).all(|i| be32(b, 12 + 4 * i).is_some_and(|at| sfnt_at(b, at))).then_some("font/collection")
        }
        b"OTTO" => sfnt_at(b, 0).then_some("font/otf"),
        [0, 1, 0, 0] | b"true" => sfnt_at(b, 0).then_some("font/ttf"),
        _ => None,
    }
}

/// An SFNT's table directory at `at`: every table it lists inside the file.
fn sfnt_at(b: &[u8], at: usize) -> bool {
    let Some(tables) = be16(b, at + 4) else { return false };
    (1..=512).contains(&tables)
        && (0..tables).all(|i| {
            let rec = at + 12 + 16 * i;
            matches!((be32(b, rec + 8), be32(b, rec + 12)), (Some(off), Some(len)) if off.checked_add(len).is_some_and(|end| end <= b.len()))
        })
}

/// Another site's font, fetched by roll from its URL when it keeps a recording (one past the
/// recorder's `data:` budget, or one the visitor's browser couldn't read): whole, within
/// [`FONT_MAX`], and only a WOFF2, WOFF, TrueType or OpenType font by its bytes (never a
/// collection, whatever its `Content-Type` said).
pub fn outside_font(body: &[u8]) -> Option<&'static str> {
    (!body.is_empty() && body.len() <= FONT_MAX).then_some(())?;
    font(body).filter(|t| matches!(*t, "font/woff2" | "font/woff" | "font/ttf" | "font/otf"))
}

/// The most bytes of a photo read to be shrunk: a 40-megapixel JPEG is about 12 MiB.
pub const SHRINK_IN_MAX: usize = 16 << 20;
/// The most pixels a photo to shrink may say it holds (a phone's 48-megapixel photo is past it),
/// and the longest side: what Chromium decodes in the sandbox's 1 GiB (4 bytes a pixel).
pub const SHRINK_PIXELS: u64 = 40_000_000;
pub const SHRINK_SIDE: u32 = 16_384;
/// The most photos one recording has shrunk (each is a picture past 1 MiB: 0.6% of 644
/// measured, so a page shows one or two).
pub const SHRINK_AT_MOST: usize = 4;
/// The most CSS pixels a picture is taken as shown at, each way (a size the recorder sent is the
/// page's word), and the screen density a shrunk photo keeps: twice its CSS pixels, a
/// high-density screen's, so it plays as sharp as it was shown.
pub const SHOWN_MAX: u32 = 4096;
pub const DENSITY: u32 = 2;

/// A photo to shrink outside rolld: its bytes and its type (checked: [`big_picture`]), scaled by
/// `scale` (0 to 1) after its own orientation, as a WebP of at most [`PICTURE_MAX`] whose sides
/// are at most `side` pixels.
#[derive(Clone, Debug, PartialEq)]
pub struct Shrink {
    pub bytes: Vec<u8>,
    pub kind: &'static str,
    pub scale: f64,
    pub side: u32,
}

/// A picture past [`PICTURE_MAX`] that may be shrunk (`declared`: its `Content-Type`), shown at
/// most at `shown` CSS pixels: what to ask the sandbox, or why it isn't kept. Only a whole PNG,
/// JPEG, WebP or AVIF its service called an image, still (a GIF, an animated WebP or an AVIF
/// sequence would lose its motion; an SVG is no photo), within [`SHRINK_IN_MAX`] and the pixels
/// its header says it holds within [`SHRINK_PIXELS`] and [`SHRINK_SIDE`]. Read from its header
/// only: nothing is decoded.
pub fn big_picture(declared: &str, body: &[u8], shown: (u32, u32)) -> Result<Shrink, String> {
    let mib = |n: usize| format!("{:.1} MiB", n as f64 / f64::from(1 << 20));
    if body.len() > SHRINK_IN_MAX {
        return Err(format!("past the {} a photo is read at to be shrunk", mib(SHRINK_IN_MAX)));
    }
    let declared = declared.split(';').next().unwrap_or("").trim().to_ascii_lowercase();
    let Some(kind) = PICTURE_TYPES.contains(&declared.as_str()).then(|| picture(body)).flatten() else {
        return Err("not a whole picture".into());
    };
    let still = match kind {
        "image/gif" => Err("a GIF isn't shrunk: its motion would be lost"),
        "image/svg+xml" => Err("an SVG isn't shrunk"),
        "image/webp" if body.get(12..16) == Some(b"VP8X") && body.get(20).is_some_and(|f| f & 0x02 != 0) => Err("an animated WebP isn't shrunk"),
        "image/avif" if body.get(8..be32(body, 0).unwrap_or(0).min(body.len())).is_some_and(|b| b.chunks(4).any(|c| c == b"avis")) => Err("an AVIF sequence isn't shrunk"),
        _ => Ok(()),
    };
    still.map_err(|e| format!("{}, past {}: {e}", mib(body.len()), mib(PICTURE_MAX)))?;
    let (w, h) = dimensions(kind, body).ok_or("its header says no size")?;
    if w == 0 || h == 0 || w > SHRINK_SIDE || h > SHRINK_SIDE || u64::from(w) * u64::from(h) > SHRINK_PIXELS {
        return Err(format!("{w}×{h} pixels, past the {} million a photo is shrunk from", SHRINK_PIXELS / 1_000_000));
    }
    let (sw, sh) = (shown.0.clamp(1, SHOWN_MAX), shown.1.clamp(1, SHOWN_MAX));
    let scale = (f64::from(sw * DENSITY) / f64::from(w)).max(f64::from(sh * DENSITY) / f64::from(h)).min(1.0);
    let side = (f64::from(w.max(h)) * scale).ceil() as u32 + 1;
    Ok(Shrink { bytes: body.to_vec(), kind, scale, side })
}

/// What the sandbox made of `asked`: kept only a whole WebP within [`PICTURE_MAX`] whose header
/// says it's no larger than asked. Its bytes are the page's picture, decoded elsewhere: read here
/// as any picture is, by its header.
pub fn shrunk_ok(asked: &Shrink, out: &[u8]) -> bool {
    served_as(Kind::Picture, "image/webp", out) == Some("image/webp") && dimensions("image/webp", out).is_some_and(|(w, h)| w.max(h) <= asked.side)
}

/// A whole picture's size in pixels, as its header says (never decoded): a PNG's `IHDR`, a JPEG's
/// frame header, a WebP's frame or canvas, an AVIF's largest `ispe`.
pub fn dimensions(kind: &str, b: &[u8]) -> Option<(u32, u32)> {
    let le16 = |at: usize| b.get(at..at + 2).map(|s| u32::from(u16::from_le_bytes([s[0], s[1]])));
    let le24 = |at: usize| b.get(at..at + 3).map(|s| u32::from_le_bytes([s[0], s[1], s[2], 0]));
    match kind {
        "image/png" => (b.get(12..16) == Some(b"IHDR")).then(|| Some((be32(b, 16)? as u32, be32(b, 20)? as u32))).flatten(),
        "image/jpeg" => {
            let mut at = 2;
            while at + 9 < b.len() {
                if b[at] != 0xff {
                    return None;
                }
                let m = b[at + 1];
                if m == 0xff {
                    at += 1;
                    continue;
                }
                if (0xd0..=0xd9).contains(&m) || m == 0x01 {
                    at += 2;
                    continue;
                }
                if (0xc0..=0xcf).contains(&m) && !matches!(m, 0xc4 | 0xc8 | 0xcc) {
                    return Some((be16(b, at + 7)? as u32, be16(b, at + 5)? as u32));
                }
                at += 2 + be16(b, at + 2)?;
            }
            None
        }
        "image/webp" => match b.get(12..16)? {
            b"VP8 " => (b.get(23..26) == Some(&[0x9d, 0x01, 0x2a])).then(|| Some((le16(26)? & 0x3fff, le16(28)? & 0x3fff))).flatten(),
            b"VP8L" => {
                let bits = le32(b, 21)? as u32;
                (b.get(20) == Some(&0x2f)).then_some(((bits & 0x3fff) + 1, ((bits >> 14) & 0x3fff) + 1))
            }
            b"VP8X" => Some((le24(24)? + 1, le24(27)? + 1)),
            _ => None,
        },
        "image/avif" => {
            // Only inside its top-level `meta` box (never the pixels' `mdat`).
            let mut at = 0;
            let meta = loop {
                let size = be32(b, at)?;
                if size < 8 || at + size > b.len() {
                    return None;
                }
                if b.get(at + 4..at + 8) == Some(b"meta") {
                    break at..at + size;
                }
                at += size;
            };
            let mut best: Option<(u32, u32)> = None;
            let mut at = meta.start;
            while let Some(i) = b.get(at..meta.end).and_then(|r| r.windows(4).position(|w| w == b"ispe")) {
                let p = at + i;
                if let (Some(w), Some(h)) = (be32(b, p + 8), be32(b, p + 12)) {
                    let (w, h) = (w as u32, h as u32);
                    if best.is_none_or(|(bw, bh)| u64::from(w) * u64::from(h) > u64::from(bw) * u64::from(bh)) {
                        best = Some((w, h));
                    }
                }
                at = p + 4;
            }
            best
        }
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A picture or a font is kept only whole and as what its bytes are: a page labelled as a
    /// picture, a picture cut short (its last chunk missing, its RIFF size or WOFF length not
    /// the body's), a picture its service didn't call an image, or one past the cap, never.
    #[test]
    fn an_asset_is_kept_only_whole_and_as_what_its_bytes_are() {
        let png = {
            let mut out = Vec::new();
            image::RgbaImage::from_pixel(2, 2, image::Rgba([9, 9, 9, 255])).write_to(&mut std::io::Cursor::new(&mut out), image::ImageFormat::Png).unwrap();
            out
        };
        assert_eq!(served_as(Kind::Picture, "image/png", &png), Some("image/png"));
        // Called a JPEG by its service, played as the PNG it is.
        assert_eq!(served_as(Kind::Picture, "image/jpeg; q=1", &png), Some("image/png"));
        assert_eq!(served_as(Kind::Picture, "image/png", &png[..png.len() - 1]), None, "cut short");
        assert_eq!(served_as(Kind::Picture, "text/html", &png), None, "not called an image");
        assert_eq!(served_as(Kind::Picture, "image/png", b"<html><script>steal()</script></html>"), None);
        let webp = |size: u32, len: usize| [b"RIFF".as_slice(), &size.to_le_bytes(), b"WEBPVP8L", &vec![0; len - 16]].concat();
        assert_eq!(served_as(Kind::Picture, "image/webp", &webp(24, 32)), Some("image/webp"));
        assert_eq!(served_as(Kind::Picture, "image/webp", &webp(4000, 32)), None, "its RIFF says it's longer");
        let svg = br#"<?xml version="1.0"?><svg xmlns="http://www.w3.org/2000/svg"><rect/></svg>"#;
        assert_eq!(served_as(Kind::Picture, "image/svg+xml", svg), Some("image/svg+xml"));
        assert_eq!(served_as(Kind::Picture, "image/svg+xml", &svg[..40]), None, "an SVG cut short");
        let mut big = png.clone();
        big.splice(8..8, vec![0; PICTURE_MAX]);
        assert_eq!(served_as(Kind::Picture, "image/png", &big), None, "past the cap");
        // Fonts by their bytes, whatever they're called.
        let woff2 = |len: u32, body: usize| [b"wOF2\0\x01\0\0".as_slice(), &len.to_be_bytes(), &vec![0; body - 12]].concat();
        assert_eq!(served_as(Kind::Font, "application/octet-stream", &woff2(64, 64)), Some("font/woff2"));
        assert_eq!(served_as(Kind::Font, "font/woff2", &woff2(64, 40)), None, "a WOFF2 cut short");
        let ttf = include_bytes!("../../../../apps/dashboard/src/assets/Geist-Regular.ttf");
        assert_eq!(served_as(Kind::Font, "font/ttf", ttf), Some("font/ttf"));
        assert_eq!(served_as(Kind::Font, "font/ttf", &ttf[..ttf.len() / 2]), None, "its tables past its end");
        assert_eq!(served_as(Kind::Font, "font/woff2", &png), None, "a picture isn't a font");
    }
}
