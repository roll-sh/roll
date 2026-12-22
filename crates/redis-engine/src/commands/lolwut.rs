//! LOLWUT: computer art and the version, like Valkey 9 (a Julia set), with VERSION 5 (Schotter)
//! and 6 (a skyline); other versions just print the version line.

use super::*;
use crate::util::Rng;
use std::f64::consts::PI;

/// LOLWUT [VERSION version] [version-specific arguments…]
pub fn lolwut(cx: &mut Cx, args: &[Bytes]) -> CmdResult {
    let (version, rest) = if args.len() >= 3 && eq(&args[1], "version") { (int(&args[2])? as u32, &args[3..]) } else { (9, &args[1..]) };
    let (name, v) = super::server::product(cx.cfg());
    let ver = format!("{name} ver. {v}");
    let mut rng = Rng::new();
    let text = match version {
        5 => schotter_command(rest, &mut rng, &ver)?,
        6 => skyline_command(rest, &mut rng, &ver)?,
        // The version as text starts with a 9.
        _ if version.to_string().starts_with('9') => julia_command(rest, &mut rng, &ver)?,
        _ => format!("{name} ver.{v}\n"),
    };
    Ok(Reply::Verbatim("txt", Bytes::from(text)))
}

/// The optional integer arguments, defaulted and clamped.
fn opts<const N: usize>(rest: &[Bytes], defaults: [i64; N], limits: [(i64, i64); N]) -> Result<[i64; N], Error> {
    let mut out = defaults;
    for (i, a) in rest.iter().take(N).enumerate() {
        out[i] = int(a)?;
    }
    for (v, (lo, hi)) in out.iter_mut().zip(limits) {
        *v = (*v).clamp(lo, hi);
    }
    Ok(out)
}

/// A random integer in `0..2^31` (C's `rand()` range).
fn rand(rng: &mut Rng) -> i64 {
    (rng.next_u64() >> 33) as i64
}

const RAND_MAX: f64 = 2147483647.0;

struct Canvas {
    width: i64,
    height: i64,
    pixels: Vec<u8>,
}

impl Canvas {
    fn new(width: i64, height: i64, bg: u8) -> Self {
        Self { width, height, pixels: vec![bg; (width * height) as usize] }
    }

    fn set(&mut self, x: i64, y: i64, c: u8) {
        if x >= 0 && x < self.width && y >= 0 && y < self.height {
            self.pixels[(x + y * self.width) as usize] = c;
        }
    }

    fn get(&self, x: i64, y: i64) -> u8 {
        if x >= 0 && x < self.width && y >= 0 && y < self.height { self.pixels[(x + y * self.width) as usize] } else { 0 }
    }

    /// Bresenham.
    fn line(&mut self, mut x1: i64, mut y1: i64, x2: i64, y2: i64, c: u8) {
        let (dx, dy) = ((x2 - x1).abs(), (y2 - y1).abs());
        let (sx, sy) = (if x1 < x2 { 1 } else { -1 }, if y1 < y2 { 1 } else { -1 });
        let mut err = dx - dy;
        loop {
            self.set(x1, y1, c);
            if x1 == x2 && y1 == y2 {
                break;
            }
            let e2 = err * 2;
            if e2 > -dy {
                err -= dy;
                x1 += sx;
            }
            if e2 < dx {
                err += dx;
                y1 += sy;
            }
        }
    }

    /// A square centred at x,y with the given side and rotation.
    fn square(&mut self, x: i64, y: i64, size: f32, angle: f32, c: u8) {
        // C's float arithmetic and truncated constant, so the points land on the same pixels.
        #[allow(clippy::approx_constant)]
        let size = ((size as f64 / 1.414_213_562_3) as f32 as f64).round();
        let mut k = (PI / 4.0 + angle as f64) as f32;
        let mut px = [0i64; 4];
        let mut py = [0i64; 4];
        for j in 0..4 {
            px[j] = ((k as f64).sin() * size + x as f64).round() as i64;
            py[j] = ((k as f64).cos() * size + y as f64).round() as i64;
            k = (k as f64 + PI / 2.0) as f32;
        }
        for j in 0..4 {
            self.line(px[j], py[j], px[(j + 1) % 4], py[(j + 1) % 4], c);
        }
    }

    /// Braille characters, each a 2x4 block of pixels.
    fn braille(&self) -> String {
        let mut s = String::new();
        let mut y = 0;
        while y < self.height {
            let mut x = 0;
            while x < self.width {
                let mut b = 0u32;
                for (bit, (dx, dy)) in [(0, 0), (0, 1), (0, 2), (1, 0), (1, 1), (1, 2), (0, 3), (1, 3)].into_iter().enumerate() {
                    if self.get(x + dx, y + dy) != 0 {
                        b |= 1 << bit;
                    }
                }
                s.push(char::from_u32(0x2800 + b).unwrap());
                x += 2;
            }
            if y != self.height - 1 {
                s.push('\n');
            }
            y += 4;
        }
        s
    }
}

/// LOLWUT VERSION 5 [columns] [squares-per-row] [squares-per-col]: Georg Nees' Schotter.
fn schotter_command(rest: &[Bytes], rng: &mut Rng, ver: &str) -> Result<String, Error> {
    let [cols, per_row, per_col] = opts(rest, [66, 8, 12], [(1, 1000), (1, 200), (1, 200)])?;
    let width = cols * 2;
    let padding = if width > 4 { 2 } else { 0 };
    let side = (width - padding * 2) as f32 / per_row as f32;
    let height = (side * per_col as f32) as i64 + padding * 2;
    let mut c = Canvas::new(width, height, 0);
    for y in 0..per_col {
        for x in 0..per_row {
            let mut sx = (x as f32 * side + side / 2.0) as i64 + padding;
            let mut sy = (y as f32 * side + side / 2.0) as i64 + padding;
            let mut angle = 0.0f32;
            if y > 1 {
                let mut r = [0f32; 3];
                for v in &mut r {
                    *v = (rand(rng) as f64 / RAND_MAX) as f32 / per_col as f32 * y as f32;
                }
                for v in &mut r {
                    if rand(rng) % 2 == 1 {
                        *v = -*v;
                    }
                }
                angle = r[0];
                sx = (sx as f32 + r[1] * side / 3.0) as i64;
                sy = (sy as f32 + r[2] * side / 3.0) as i64;
            }
            c.square(sx, sy, side, angle, 1);
        }
    }
    Ok(format!("{}\nGeorg Nees - schotter, plotter on paper, 1968. {ver}\n", c.braille()))
}

struct Skyscraper {
    xoff: i64,
    width: i64,
    height: i64,
    windows: bool,
    color: u8,
}

fn skyscraper(c: &mut Canvas, s: &Skyscraper, rng: &mut Rng) {
    let start = c.height - 1;
    let end = start - s.height + 1;
    let mut y = start;
    while y >= end {
        for x in s.xoff..s.xoff + s.width {
            // The roof is four pixels narrower.
            if y == end && (x <= s.xoff + 1 || x >= s.xoff + s.width - 2) {
                continue;
            }
            let mut color = s.color;
            if s.windows && x > s.xoff + 1 && x < s.xoff + s.width - 2 && y > end + 1 && y < start - 1 {
                let relx = x - (s.xoff + 1);
                let rely = y - (end + 1);
                // Windows two pixels wide, one tall.
                if (relx / 2) % 2 != 0 && rely % 2 != 0 {
                    loop {
                        color = 1 + (rand(rng) % 2) as u8;
                        if color != s.color {
                            break;
                        }
                    }
                    if relx % 2 != 0 {
                        color = c.get(x - 1, y);
                    }
                }
            }
            c.set(x, y, color);
        }
        y -= 1;
    }
}

/// LOLWUT VERSION 6 [columns] [rows]: a skyline of the 8 bit games' parallax backgrounds.
fn skyline_command(rest: &[Bytes], rng: &mut Rng, ver: &str) -> Result<String, Error> {
    let [cols, rows] = opts(rest, [80, 20], [(1, 1000), (1, 1000)])?;
    let mut c = Canvas::new(cols, rows, 3);
    // Background buildings without windows, the lighter ones behind.
    for color in [2u8, 1] {
        let mut offset = -10;
        while offset < c.width {
            offset += rand(rng) % 8;
            let width = 10 + rand(rng) % 9;
            let height = if color == 2 { c.height / 2 + rand(rng) % c.height / 2 } else { c.height / 2 + rand(rng) % c.height / 3 };
            skyscraper(&mut c, &Skyscraper { xoff: offset, width, height, windows: false, color }, rng);
            offset += if color == 2 { width / 2 } else { width + 1 };
        }
    }
    // Foreground buildings with windows.
    let mut offset = -10;
    while offset < c.width {
        offset += rand(rng) % 8;
        let mut width = 5 + rand(rng) % 14;
        if width % 4 != 0 {
            width += width % 3;
        }
        let height = c.height / 3 + rand(rng) % c.height / 2;
        skyscraper(&mut c, &Skyscraper { xoff: offset, width, height, windows: true, color: 0 }, rng);
        offset += width + 5;
    }
    let mut s = String::new();
    for y in 0..c.height {
        for x in 0..c.width {
            let esc = match c.get(x, y) {
                0 => "0;30;40m",
                1 => "0;90;100m",
                2 => "0;37;47m",
                3 => "0;97;107m",
                _ => "0;30;40m",
            };
            s.push_str("\x1b[");
            s.push_str(esc);
            s.push_str(" \x1b[0m");
        }
        if y != c.height - 1 {
            s.push('\n');
        }
    }
    s.push_str("\nDedicated to the 8 bit game developers of past and present.\nOriginal 8 bit image from Plaguemon by hikikomori. ");
    s.push_str(ver);
    s.push('\n');
    Ok(s)
}

/// How many iterations a point of the plane stays bounded, from nothing to a lot.
const DENSITY: &[u8] = b" .:-=+*%#&@\0";

/// LOLWUT (VERSION 9) [columns rows] [real imaginary]: a Julia set, of a random constant unless
/// one is given.
fn julia_command(rest: &[Bytes], rng: &mut Rng, ver: &str) -> Result<String, Error> {
    if rest.len() == 1 || rest.len() == 3 || rest.len() > 4 {
        return Err(Error::new("ERR Syntax error. Use: LOLWUT [columns rows] [real imaginary]"));
    }
    let [cols, rows] = opts(rest, [80, 40], [(1, 160), (1, 80)])?;
    let (cr, ci) = match rest {
        [_, _, re, im] => (float(re)? as f32, float(im)? as f32),
        _ => {
            let mut unit = || rand(rng) as f32 / RAND_MAX as f32 * 2.0 - 1.0;
            (unit(), unit())
        }
    };
    let last = DENSITY.len() - 2;
    let mut s = String::new();
    for i in 0..rows {
        for j in 0..cols {
            let mut x = -2.0 + 4.0 * (j as f32 + 0.5) / cols as f32;
            let mut y = 2.0 - 4.0 * (i as f32 + 0.5) / rows as f32;
            let mut n = 0;
            while n <= last {
                (x, y) = (x * x - y * y + cr, 2.0 * x * y + ci);
                if x * x + y * y > 4.0 {
                    break;
                }
                n += 1;
            }
            s.push(DENSITY[n.min(last)] as char);
        }
        s.push('\n');
    }
    s.push_str(&format!("Ascii representation of Julia set with constant {cr:.2} + {ci:.2}i\nDon't forget to have fun! {ver}\n"));
    Ok(s)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn schotter_has_the_grid_size() {
        let mut rng = Rng::seeded(1);
        let s = schotter_command(&[], &mut rng, "Valkey ver. 9.2.2").unwrap();
        let art: Vec<&str> = s.lines().take_while(|l| !l.is_empty()).collect();
        // 66 columns of braille; (side * 12 + 4) / 4 rows, side = (132 - 4) / 8.
        assert!(art.iter().all(|l| l.chars().count() == 66));
        assert_eq!(art.len(), (16 * 12 + 4_usize).div_ceil(4));
    }

    #[test]
    fn julia_set_of_a_given_constant() {
        let args: Vec<Bytes> = ["20", "4", "0.3", "0.5"].iter().map(|a| Bytes::from_static(a.as_bytes())).collect();
        let s = julia_command(&args, &mut Rng::seeded(7), "Valkey ver. 9.2.2").unwrap();
        assert_eq!(s.lines().take(4).map(str::len).collect::<Vec<_>>(), [20; 4]);
        assert!(s.ends_with("constant 0.30 + 0.50i\nDon't forget to have fun! Valkey ver. 9.2.2\n"));
        assert!(julia_command(&args[..3], &mut Rng::seeded(7), "").is_err());
    }
}
