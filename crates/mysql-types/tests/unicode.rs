//! Every code point up to 200,000 against a MySQL 8.4.13: WEIGHT_STRING under each Unicode table, UPPER
//! and LOWER. The server's 197,953 answers are here as checksums (FNV-1a over each answer's
//! hexadecimal digits and a newline).

use mysql_types::Collation;

fn checksum(answers: impl Iterator<Item = Vec<u8>>) -> u64 {
    let mut h = 0xcbf2_9ce4_8422_2325u64;
    let mut eat = |b: u8| h = (h ^ b as u64).wrapping_mul(0x100_0000_01b3);
    for a in answers {
        for x in a {
            let digit = |d: u8| b"0123456789ABCDEF"[d as usize];
            eat(digit(x >> 4));
            eat(digit(x & 15));
        }
        eat(b'\n');
    }
    h
}

fn all() -> impl Iterator<Item = char> {
    (0..=200_000).filter_map(char::from_u32)
}

fn bytes(c: char) -> Vec<u8> {
    c.to_string().into_bytes()
}

#[test]
fn weights_are_the_servers() {
    std::thread::scope(|s| {
        for (name, want) in [
            ("utf8mb4_general_ci", 0x4e80_cfcb_c5c7_d8f4),
            ("utf8mb4_unicode_ci", 0x9ec7_6fe5_d601_ca62),
            ("utf8mb4_unicode_520_ci", 0x82a6_eeee_635b_d152),
            ("utf8mb4_0900_as_cs", 0x92a2_db32_3b19_fb7c),
        ] {
            s.spawn(move || {
                let c = Collation::by_name(name).unwrap();
                assert_eq!(checksum(all().map(|x| c.weight_string(&bytes(x)))), want, "{name}");
            });
        }
    });
}

#[test]
fn upper_and_lower_case_are_the_servers() {
    // The server answers nothing where the other case takes more bytes in UTF-8; here it's the letter.
    const LONGER_UPPER: [u32; 17] = [575, 576, 592, 593, 594, 604, 609, 613, 614, 618, 619, 620, 625, 637, 647, 669, 670];
    const LONGER_LOWER: [u32; 2] = [570, 574];
    let (new, old) = (Collation::DEFAULT, Collation::by_name("utf8mb4_general_ci").unwrap());
    let but = |list: &'static [u32]| all().filter(move |c| !list.contains(&(*c as u32)));
    assert_eq!(checksum(but(&LONGER_UPPER).map(|c| new.upper(&bytes(c)))), 0x7445_d904_928f_5e9d);
    assert_eq!(checksum(but(&LONGER_LOWER).map(|c| new.lower(&bytes(c)))), 0x72e6_6142_49b7_dd9c);
    assert_eq!(checksum(all().map(|c| old.upper(&bytes(c)))), 0xf2ec_4a49_4651_2df6);
    assert_eq!(checksum(all().map(|c| old.lower(&bytes(c)))), 0x3c0e_76cd_7842_50d7);
}
