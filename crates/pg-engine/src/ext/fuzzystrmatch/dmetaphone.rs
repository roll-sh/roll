//! Double Metaphone (Lawrence Philips' algorithm), for fuzzystrmatch's `dmetaphone` and
//! `dmetaphone_alt`: from Apache Commons Codec 1.15's `DoubleMetaphone` (Apache-2.0,
//! https://commons.apache.org/codec), by way of roll search's port of it
//! (crates/search-analysis/src/phonetic/metaphone.rs on main), over bytes.
//!
//! Where PostgreSQL 18.6 answers otherwise than Commons Codec, the difference is written from the
//! server's answers alone (1.1 million words, real and random, compared), not from its source:
//! dmetaphone.c comes from a Perl module under Perl's licence, so don't port from it here.

/// The longest code.
const MAX: usize = 4;

/// The primary and the alternate code.
pub(super) fn double_metaphone(input: &[u8]) -> (String, String) {
    let v = Dm { s: input.to_ascii_uppercase() };
    let slavo = v.slavo_germanic();
    let mut r = DmResult { primary: Vec::new(), alternate: Vec::new() };
    let len = v.s.len() as isize;
    let mut i: isize = if ["GN", "KN", "PN", "WR", "PS"].iter().any(|p| v.starts_with(p)) { 1 } else { 0 };
    while !r.complete() && i < len {
        i = match v.at(i) {
            b'A' | b'E' | b'I' | b'O' | b'U' | b'Y' => {
                if i == 0 {
                    r.add(b'A');
                }
                i + 1
            }
            b'B' => {
                r.add(b'P');
                v.skip_double(i, b'B')
            }
            // (Ç and Ñ in Latin-1; in UTF-8 the first byte of U+01C0 to U+01FF and of U+0440 to U+047F.)
            0xC7 => {
                r.add(b'S');
                i + 1
            }
            b'C' => v.handle_c(&mut r, i),
            b'D' => v.handle_d(&mut r, i),
            b'F' => {
                r.add(b'F');
                v.skip_double(i, b'F')
            }
            b'G' => v.handle_g(&mut r, i, slavo),
            b'H' => v.handle_h(&mut r, i),
            b'J' => v.handle_j(&mut r, i, slavo),
            b'K' => {
                r.add(b'K');
                v.skip_double(i, b'K')
            }
            b'L' => v.handle_l(&mut r, i),
            b'M' => {
                r.add(b'M');
                if v.condition_m0(i) { i + 2 } else { i + 1 }
            }
            b'N' => {
                r.add(b'N');
                v.skip_double(i, b'N')
            }
            0xD1 => {
                r.add(b'N');
                i + 1
            }
            b'P' => v.handle_p(&mut r, i),
            b'Q' => {
                r.add(b'K');
                v.skip_double(i, b'Q')
            }
            b'R' => v.handle_r(&mut r, i, slavo),
            b'S' => v.handle_s(&mut r, i, slavo),
            b'T' => v.handle_t(&mut r, i),
            b'V' => {
                r.add(b'F');
                v.skip_double(i, b'V')
            }
            b'W' => v.handle_w(&mut r, i),
            b'X' => v.handle_x(&mut r, i),
            b'Z' => v.handle_z(&mut r, i, slavo),
            _ => i + 1,
        };
    }
    let text = |code: Vec<u8>| code.into_iter().map(char::from).collect();
    (text(r.primary), text(r.alternate))
}

struct DmResult {
    primary: Vec<u8>,
    alternate: Vec<u8>,
}

impl DmResult {
    fn add(&mut self, c: u8) {
        self.add_primary(c);
        self.add_alternate(c);
    }
    fn add2(&mut self, p: u8, a: u8) {
        self.add_primary(p);
        self.add_alternate(a);
    }
    fn add_primary(&mut self, c: u8) {
        if self.primary.len() < MAX {
            self.primary.push(c);
        }
    }
    fn add_alternate(&mut self, c: u8) {
        if self.alternate.len() < MAX {
            self.alternate.push(c);
        }
    }
    fn adds(&mut self, s: &str) {
        self.adds2(s, s);
    }
    fn adds2(&mut self, p: &str, a: &str) {
        for (buf, v) in [(&mut self.primary, p), (&mut self.alternate, a)] {
            let room = MAX.saturating_sub(buf.len());
            buf.extend(v.bytes().take(room));
        }
    }
    fn complete(&self) -> bool {
        self.primary.len() >= MAX && self.alternate.len() >= MAX
    }
}

struct Dm {
    s: Vec<u8>,
}

impl Dm {
    fn len(&self) -> isize {
        self.s.len() as isize
    }

    /// The byte at `i`: 0 outside the word.
    fn at(&self, i: isize) -> u8 {
        if i < 0 || i >= self.len() { 0 } else { self.s[i as usize] }
    }

    fn vowel(c: u8) -> bool {
        matches!(c, b'A' | b'E' | b'I' | b'O' | b'U' | b'Y')
    }

    /// Whether the `len` bytes at `start` are one of `criteria`.
    fn has(&self, start: isize, len: isize, criteria: &[&str]) -> bool {
        if start < 0 || start + len > self.len() {
            return false;
        }
        let target = &self.s[start as usize..(start + len) as usize];
        criteria
            .iter()
            .any(|c| c.len() == target.len() && c.as_bytes() == target)
    }

    fn starts_with(&self, p: &str) -> bool {
        self.has(0, p.len() as isize, &[p])
    }

    fn index_of(&self, p: &str) -> bool {
        self.s.windows(p.len()).any(|w| w == p.as_bytes())
    }

    fn slavo_germanic(&self) -> bool {
        self.s.contains(&b'W') || self.s.contains(&b'K') || self.index_of("CZ") || self.index_of("WITZ")
    }

    fn skip_double(&self, i: isize, c: u8) -> isize {
        if self.at(i + 1) == c { i + 2 } else { i + 1 }
    }

    fn handle_c(&self, r: &mut DmResult, mut i: isize) -> isize {
        if self.condition_c0(i) {
            r.add(b'K');
            i += 2;
        } else if i == 0 && self.has(i, 6, &["CAESAR"]) {
            r.add(b'S');
            i += 2;
        } else if self.has(i, 2, &["CH"]) {
            i = self.handle_ch(r, i);
        } else if self.has(i, 2, &["CZ"]) && !self.has(i - 2, 4, &["WICZ"]) {
            r.add2(b'S', b'X');
            i += 2;
        } else if self.has(i + 1, 3, &["CIA"]) {
            r.add(b'X');
            i += 3;
        } else if self.has(i, 2, &["CC"]) && !(i == 1 && self.at(0) == b'M') {
            return self.handle_cc(r, i);
        } else if self.has(i, 2, &["CK", "CG", "CQ"]) {
            r.add(b'K');
            i += 2;
        } else if self.has(i, 2, &["CI", "CE", "CY"]) {
            if self.has(i, 3, &["CIO", "CIE", "CIA"]) {
                r.add2(b'S', b'X');
            } else {
                r.add(b'S');
            }
            i += 2;
        } else {
            r.add(b'K');
            if self.has(i + 1, 2, &[" C", " Q", " G"]) {
                i += 3;
            } else if self.has(i + 1, 1, &["C", "K", "Q"]) && !self.has(i + 1, 2, &["CE", "CI"]) {
                i += 2;
            } else {
                i += 1;
            }
        }
        i
    }

    fn handle_cc(&self, r: &mut DmResult, i: isize) -> isize {
        if self.has(i + 2, 1, &["I", "E", "H"]) && !self.has(i + 2, 2, &["HU"]) {
            if (i == 1 && self.at(i - 1) == b'A') || self.has(i - 1, 5, &["UCCEE", "UCCES"]) {
                r.adds("KS");
            } else {
                r.add(b'X');
            }
            i + 3
        } else {
            r.add(b'K');
            i + 2
        }
    }

    fn handle_ch(&self, r: &mut DmResult, i: isize) -> isize {
        if i > 0 && self.has(i, 4, &["CHAE"]) {
            r.add2(b'K', b'X');
        } else if self.condition_ch0(i) || self.condition_ch1(i) {
            r.add(b'K');
        } else if i > 0 {
            if self.has(0, 2, &["MC"]) {
                r.add(b'K');
            } else {
                r.add2(b'X', b'K');
            }
        } else {
            r.add(b'X');
        }
        i + 2
    }

    fn handle_d(&self, r: &mut DmResult, i: isize) -> isize {
        if self.has(i, 2, &["DG"]) {
            if self.has(i + 2, 1, &["I", "E", "Y"]) {
                r.add(b'J');
                i + 3
            } else {
                r.adds("TK");
                i + 2
            }
        } else if self.has(i, 2, &["DT", "DD"]) {
            r.add(b'T');
            i + 2
        } else {
            r.add(b'T');
            i + 1
        }
    }

    fn handle_g(&self, r: &mut DmResult, i: isize, slavo: bool) -> isize {
        if self.at(i + 1) == b'H' {
            return self.handle_gh(r, i);
        }
        if self.at(i + 1) == b'N' {
            if i == 1 && Self::vowel(self.at(0)) && !slavo {
                r.adds2("KN", "N");
            } else if !self.has(i + 2, 2, &["EY"]) && self.at(i + 1) != b'Y' && !slavo {
                r.adds2("N", "KN");
            } else {
                r.adds("KN");
            }
            return i + 2;
        }
        if self.has(i + 1, 2, &["LI"]) && !slavo {
            r.adds2("KL", "L");
            return i + 2;
        }
        if i == 0
            && (self.at(i + 1) == b'Y'
                || self.has(i + 1, 2, &["ES", "EP", "EB", "EL", "EY", "IB", "IL", "IN", "IE", "EI", "ER"]))
        {
            r.add2(b'K', b'J');
            return i + 2;
        }
        if (self.has(i + 1, 2, &["ER"]) || self.at(i + 1) == b'Y')
            && !self.has(0, 6, &["DANGER", "RANGER", "MANGER"])
            && !self.has(i - 1, 1, &["E", "I"])
            && !self.has(i - 1, 3, &["RGY", "OGY"])
        {
            r.add2(b'K', b'J');
            return i + 2;
        }
        if self.has(i + 1, 1, &["E", "I", "Y"]) || self.has(i - 1, 4, &["AGGI", "OGGI"]) {
            if self.has(0, 4, &["VAN ", "VON "]) || self.has(0, 3, &["SCH"]) || self.has(i + 1, 2, &["ET"]) {
                r.add(b'K');
            } else if self.has(i + 1, 3, &["IER"]) && matches!(self.at(i + 4), 0 | b' ') {
                // (Commons Codec takes IER anywhere; 18.6 only at the end of the word or before a space.)
                r.add(b'J');
            } else {
                r.add2(b'J', b'K');
            }
            return i + 2;
        }
        if self.at(i + 1) == b'G' {
            r.add(b'K');
            return i + 2;
        }
        r.add(b'K');
        i + 1
    }

    fn handle_gh(&self, r: &mut DmResult, i: isize) -> isize {
        if i > 0 && !Self::vowel(self.at(i - 1)) {
            r.add(b'K');
        } else if i == 0 {
            r.add(if self.at(i + 2) == b'I' { b'J' } else { b'K' });
        } else if (i > 1 && self.has(i - 2, 1, &["B", "H", "D"]))
            || (i > 2 && self.has(i - 3, 1, &["B", "H", "D"]))
            || (i > 3 && self.has(i - 4, 1, &["B", "H"]))
        {
        } else if i > 2 && self.at(i - 1) == b'U' && self.has(i - 3, 1, &["C", "G", "L", "R", "T"]) {
            r.add(b'F');
        } else if i > 0 && self.at(i - 1) != b'I' {
            r.add(b'K');
        }
        i + 2
    }

    fn handle_h(&self, r: &mut DmResult, i: isize) -> isize {
        if (i == 0 || Self::vowel(self.at(i - 1))) && Self::vowel(self.at(i + 1)) {
            r.add(b'H');
            i + 2
        } else {
            i + 1
        }
    }

    fn handle_j(&self, r: &mut DmResult, i: isize, slavo: bool) -> isize {
        if self.has(i, 4, &["JOSE"]) || self.has(0, 4, &["SAN "]) {
            if (i == 0 && self.at(i + 4) == b' ') || self.len() == 4 || self.has(0, 4, &["SAN "]) {
                r.add(b'H');
            } else {
                r.add2(b'J', b'H');
            }
            return i + 1;
        }
        if i == 0 && !self.has(i, 4, &["JOSE"]) {
            r.add2(b'J', b'A');
        } else if Self::vowel(self.at(i - 1)) && !slavo && matches!(self.at(i + 1), b'A' | b'O') {
            r.add2(b'J', b'H');
        } else if i == self.len() - 1 {
            // (Commons Codec adds a space to the alternate code; 18.6 adds nothing.)
            r.add_primary(b'J');
        } else if !self.has(i + 1, 1, &["L", "T", "K", "S", "N", "M", "B", "Z"])
            && !self.has(i - 1, 1, &["S", "K", "L"])
        {
            r.add(b'J');
        }
        self.skip_double(i, b'J')
    }

    fn handle_l(&self, r: &mut DmResult, i: isize) -> isize {
        if self.at(i + 1) == b'L' {
            if self.condition_l0(i) {
                r.add_primary(b'L');
            } else {
                r.add(b'L');
            }
            i + 2
        } else {
            r.add(b'L');
            i + 1
        }
    }

    fn handle_p(&self, r: &mut DmResult, i: isize) -> isize {
        if self.at(i + 1) == b'H' {
            r.add(b'F');
            i + 2
        } else {
            r.add(b'P');
            if self.has(i + 1, 1, &["P", "B"]) { i + 2 } else { i + 1 }
        }
    }

    fn handle_r(&self, r: &mut DmResult, i: isize, slavo: bool) -> isize {
        if i == self.len() - 1 && !slavo && self.has(i - 2, 2, &["IE"]) && !self.has(i - 4, 2, &["ME", "MA"]) {
            r.add_alternate(b'R');
        } else {
            r.add(b'R');
        }
        self.skip_double(i, b'R')
    }

    fn handle_s(&self, r: &mut DmResult, i: isize, slavo: bool) -> isize {
        if self.has(i - 1, 3, &["ISL", "YSL"]) {
            i + 1
        } else if i == 0 && self.has(i, 5, &["SUGAR"]) {
            r.add2(b'X', b'S');
            i + 1
        } else if self.has(i, 2, &["SH"]) {
            if self.has(i + 1, 4, &["HEIM", "HOEK", "HOLM", "HOLZ"]) {
                r.add(b'S');
            } else {
                r.add(b'X');
            }
            i + 2
        } else if self.has(i, 3, &["SIO", "SIA"]) || self.has(i, 4, &["SIAN"]) {
            if slavo {
                r.add(b'S');
            } else {
                r.add2(b'S', b'X');
            }
            i + 3
        } else if (i == 0 && self.has(i + 1, 1, &["M", "N", "L", "W"])) || self.has(i + 1, 1, &["Z"]) {
            r.add2(b'S', b'X');
            if self.has(i + 1, 1, &["Z"]) { i + 2 } else { i + 1 }
        } else if self.has(i, 2, &["SC"]) {
            self.handle_sc(r, i)
        } else {
            if i == self.len() - 1 && self.has(i - 2, 2, &["AI", "OI"]) {
                r.add_alternate(b'S');
            } else {
                r.add(b'S');
            }
            if self.has(i + 1, 1, &["S", "Z"]) { i + 2 } else { i + 1 }
        }
    }

    fn handle_sc(&self, r: &mut DmResult, i: isize) -> isize {
        if self.at(i + 2) == b'H' {
            if self.has(i + 3, 2, &["OO", "ER", "EN", "UY", "ED", "EM"]) {
                if self.has(i + 3, 2, &["ER", "EN"]) {
                    r.adds2("X", "SK");
                } else {
                    r.adds("SK");
                }
            } else if i == 0 && !Self::vowel(self.at(3)) && self.at(3) != b'W' {
                r.add2(b'X', b'S');
            } else {
                r.add(b'X');
            }
        } else if self.has(i + 2, 1, &["I", "E", "Y"]) {
            r.add(b'S');
        } else {
            r.adds("SK");
        }
        i + 3
    }

    fn handle_t(&self, r: &mut DmResult, i: isize) -> isize {
        if self.has(i, 4, &["TION"]) || self.has(i, 3, &["TIA", "TCH"]) {
            r.add(b'X');
            i + 3
        } else if self.has(i, 2, &["TH"]) || self.has(i, 3, &["TTH"]) {
            if self.has(i + 2, 2, &["OM", "AM"]) || self.has(0, 4, &["VAN ", "VON "]) || self.has(0, 3, &["SCH"]) {
                r.add(b'T');
            } else {
                r.add2(b'0', b'T');
            }
            i + 2
        } else {
            r.add(b'T');
            if self.has(i + 1, 1, &["T", "D"]) { i + 2 } else { i + 1 }
        }
    }

    fn handle_w(&self, r: &mut DmResult, i: isize) -> isize {
        if self.has(i, 2, &["WR"]) {
            r.add(b'R');
            return i + 2;
        }
        // (Commons Codec ends here for a first W; 18.6 still finds WICZ and WITZ at it.)
        if i == 0 && Self::vowel(self.at(i + 1)) {
            r.add2(b'A', b'F');
        } else if i == 0 && self.has(i, 2, &["WH"]) {
            r.add(b'A');
        }
        if (i == self.len() - 1 && Self::vowel(self.at(i - 1)))
            || self.has(i - 1, 5, &["EWSKI", "EWSKY", "OWSKI", "OWSKY"])
            || self.has(0, 3, &["SCH"])
        {
            r.add_alternate(b'F');
            i + 1
        } else if self.has(i, 4, &["WICZ", "WITZ"]) {
            r.adds2("TS", "FX");
            i + 4
        } else {
            i + 1
        }
    }

    fn handle_x(&self, r: &mut DmResult, i: isize) -> isize {
        if i == 0 {
            r.add(b'S');
            return i + 1;
        }
        if !(i == self.len() - 1 && (self.has(i - 3, 3, &["IAU", "EAU"]) || self.has(i - 2, 2, &["AU", "OU"]))) {
            r.adds("KS");
        }
        if self.has(i + 1, 1, &["C", "X"]) { i + 2 } else { i + 1 }
    }

    fn handle_z(&self, r: &mut DmResult, i: isize, slavo: bool) -> isize {
        if self.at(i + 1) == b'H' {
            r.add(b'J');
            return i + 2;
        }
        if self.has(i + 1, 2, &["ZO", "ZI", "ZA"]) || (slavo && i > 0 && self.at(i - 1) != b'T') {
            r.adds2("S", "TS");
        } else {
            r.add(b'S');
        }
        self.skip_double(i, b'Z')
    }

    fn condition_c0(&self, i: isize) -> bool {
        if self.has(i, 4, &["CHIA"]) {
            true
        } else if i <= 1 || Self::vowel(self.at(i - 2)) || !self.has(i - 1, 3, &["ACH"]) {
            false
        } else {
            let c = self.at(i + 2);
            (c != b'I' && c != b'E') || self.has(i - 2, 6, &["BACHER", "MACHER"])
        }
    }

    fn condition_ch0(&self, i: isize) -> bool {
        i == 0
            && (self.has(i + 1, 5, &["HARAC", "HARIS"]) || self.has(i + 1, 3, &["HOR", "HYM", "HIA", "HEM"]))
            && !self.has(0, 5, &["CHORE"])
    }

    fn condition_ch1(&self, i: isize) -> bool {
        self.has(0, 4, &["VAN ", "VON "])
            || self.has(0, 3, &["SCH"])
            || self.has(i - 2, 6, &["ORCHES", "ARCHIT", "ORCHID"])
            || self.has(i + 2, 1, &["T", "S"])
            || ((self.has(i - 1, 1, &["A", "O", "U", "E"]) || i == 0)
                && (self.has(i + 2, 1, &["L", "R", "N", "M", "B", "H", "F", "V", "W", " "]) || i + 1 == self.len() - 1))
    }

    fn condition_l0(&self, i: isize) -> bool {
        let n = self.len();
        (i == n - 3 && self.has(i - 1, 4, &["ILLO", "ILLA", "ALLE"]))
            || ((self.has(n - 2, 2, &["AS", "OS"]) || self.has(n - 1, 1, &["A", "O"])) && self.has(i - 1, 4, &["ALLE"]))
    }

    fn condition_m0(&self, i: isize) -> bool {
        self.at(i + 1) == b'M' || (self.has(i - 1, 3, &["UMB"]) && (i + 1 == self.len() - 1 || self.has(i + 2, 2, &["ER"])))
    }
}
