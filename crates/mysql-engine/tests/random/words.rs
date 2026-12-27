//! The languages' collations at random: words of a language's own letters, those that count as one
//! (`ch`, `ll`, `aa`), upper and lower case, accents written apart. Asked is what hangs on their order
//! and on which of them are the same: indexes, unique keys, groups, joins, LIKE, windows.
//!
//! Answers are ids and counts, never words: which of the same words stands for them is the plan's choice.

use crate::generate::{Query, Rng};

/// Languages by what their collations are called, and the letters that make them different.
const LANGUAGES: &[(&str, &str)] = &[
    ("czech|slovak|cs|sk", "ch|Ch|CH|cH|c|h|i|č|ř|š|ž|á|ě|ů|ď|ť|ô|ľ"),
    ("spanish|spanish2|es|es_trad|gl", "ñ|Ñ|n|ll|Ll|LL|l|ch|Ch|c|á|ü"),
    ("danish|da|nb|nn", "aa|Aa|AA|aA|å|Å|æ|Æ|ø|ö|ä|ü|y|z|o|a"),
    ("swedish|sv", "å|ä|ö|Ä|æ|ø|ü|w|v|y|z|đ"),
    ("german2|de_pb", "ä|ae|Ae|ö|oe|ü|ue|ß|ss|SS|s|a|u"),
    ("hungarian|hu", "cs|Cs|c|dz|dzs|d|gy|ly|ny|sz|ty|zs|s|z|ő|ö|ű|ü|ó|ccs|ssz"),
    ("croatian|hr|bs|sr_latn|slovenian|sl", "lj|Lj|LJ|l|nj|Nj|n|dž|Dž|d|đ|č|ć|c|š|ž|z"),
    ("lithuanian|latvian|lt|lv", "y|Y|i|į|ī|ch|c|č|h|ą|ę|ė|š|ų|ū|ž|ģ|ķ|ļ|ņ|ŗ|k"),
    ("estonian|et", "z|Z|t|s|š|ž|õ|ä|ö|ü|u|v|w"),
    ("roman|la", "j|J|i|I|u|v|V|U|w"),
    ("ru|bg|mn_cyrl", "а|б|я|Я|ё|е|й|и|ъ|ы|э|щ|ө|ү|о|у|a|z"),
    ("turkish|tr", "ı|I|i|İ|ğ|g|ş|s|ç|c|ö|ü|h|j"),
    ("vietnamese|vi", "ă|â|a|đ|d|ê|e|ô|ơ|o|ư|u|ạ|ẩ|ồ"),
    ("polish|pl", "ą|a|ć|c|ę|e|ł|Ł|l|ń|ó|o|ś|ź|ż|z"),
    ("romanian|ro", "ă|â|a|î|i|ș|ş|s|ț|ţ|t"),
    ("icelandic|is", "á|a|ð|d|é|í|ó|ú|ý|y|þ|æ|ö|z"),
    ("esperanto|eo", "ĉ|c|ĝ|g|ĥ|h|ĵ|j|ŝ|s|ŭ|u"),
    ("persian", "آ|ا|أ|ء|ؤ|ی|ي|ک|ك|ه|ة|و"),
    ("sinhala", "ක|ඛ|ග|ං|ඃ|අ|ආ|ා|ෙ"),
    ("ja_0900_as_cs|ja_0900_as_cs_ks", "か|カ|ｶ|が|ガ|き|キ|つ|っ|ツ|ッ|は|ハ|ば|ぱ|パ|あ|ア|ぁ|ー|ゝ|ゞ|ヽ|ヾ|日|本|亜|一|漢"),
    ("zh_0900_as_cs", "中|文|阿|啊|北|京|重|庆|慶|张|章|一|二|龍|龙|你|好|ā|a"),
];

/// Those with the names of before 8.0: utf8mb4_X_ci and utf8mb3_X_ci. The others are X_0900.
const OLD: &str = "croatian|czech|danish|esperanto|estonian|german2|hungarian|icelandic|latvian|lithuanian|persian|polish|roman|romanian|sinhala|slovak|slovenian|spanish|spanish2|swedish|turkish|vietnamese";

/// All of them by name, each with its language's letters.
pub fn collations() -> Vec<(String, &'static str)> {
    let mut all = Vec::new();
    for (names, letters) in LANGUAGES {
        for name in names.split('|') {
            if name.contains("_0900") {
                all.push((format!("utf8mb4_{name}"), *letters));
            } else if OLD.split('|').any(|o| o == name) {
                all.extend([format!("utf8mb4_{name}_ci"), format!("utf8mb3_{name}_ci")].map(|c| (c, *letters)));
            } else {
                all.extend([format!("utf8mb4_{name}_0900_ai_ci"), format!("utf8mb4_{name}_0900_as_cs")].map(|c| (c, *letters)));
            }
        }
    }
    all
}

pub struct World {
    pub setup: Vec<String>,
    collation: String,
    /// Another of the same character set.
    other: String,
    letters: &'static str,
    rows: usize,
}

fn word(r: &mut Rng, letters: &str) -> String {
    let mut w = String::new();
    for _ in 0..r.below(4) + r.below(2) {
        w += &match r.below(20) {
            0..=11 => r.word(letters),
            12..=15 => r.word("a|b|o|n|s|z|A|N"),
            // Another language's, a letter and its accent apart, and what isn't a letter.
            16 => {
                let of = r.pick(LANGUAGES).1;
                r.word(of)
            }
            17 => r.word("n\u{303}|a\u{30a}|c\u{30c}|e\u{301}|o\u{308}"),
            18 => r.word("-| |1"),
            _ => r.word("e|i"),
        };
    }
    if r.pct(4) {
        w.push(' ');
    }
    // (A Japanese text that begins with one of these: MySQL takes the text's last character for the one before.)
    w.trim_start_matches(['ー', 'ゝ', 'ゞ', 'ヽ', 'ヾ']).to_string()
}

impl World {
    pub fn new(r: &mut Rng) -> World {
        let all = collations();
        let (collation, letters) = r.pick(&all).clone();
        let same: Vec<_> = all.iter().filter(|(c, _)| c[..7] == collation[..7]).collect();
        let other = r.pick(&same).0.clone();
        let ty = |n: usize| format!("VARCHAR({n}) CHARACTER SET {} COLLATE {collation}", &collation[..7]);
        let keys: Vec<&str> = ["a", "a(1)", "a(2), b", "a, b", "b DESC", "b, id"].into_iter().filter(|_| r.pct(45)).collect();
        let keys: String = keys.iter().map(|k| format!(", KEY ({k})")).collect();
        let rows = 4 + r.below(36);
        let mut setup = vec![
            format!("CREATE TABLE w (id INT PRIMARY KEY, a {}, b {}{keys})", ty(20), ty(20)),
            format!("CREATE TABLE u (a {}, n INT, UNIQUE KEY (a))", ty(20)),
        ];
        for id in 1..=rows {
            let b = if r.pct(10) { "NULL".into() } else { format!("'{}'", word(r, letters)) };
            setup.push(format!("INSERT INTO w VALUES ({id}, '{}', {b})", word(r, letters)));
        }
        World { setup, collation, other, letters, rows }
    }

    pub fn query(&self, r: &mut Rng) -> Query {
        let c = r.word("a|a|a|b");
        let x = word(r, self.letters);
        let y = word(r, self.letters);
        let op = r.word("=|=|<|<=|>|>=|<>|<=>");
        let down = r.word("|| DESC");
        let limit = r.word("||| LIMIT 1| LIMIT 5");
        let write = r.pct(12);
        let sql = match r.below(17) {
            _ if write => match r.below(6) {
                0..=2 => format!("{} INTO u VALUES ('{x}', 1), ('{y}', 2)", r.word("INSERT IGNORE|REPLACE")),
                3 => format!("INSERT u VALUES ('{x}', 1), ('{y}', 2) ON DUPLICATE KEY UPDATE n = n + 10"),
                4 => format!("UPDATE w SET {c} = '{x}' WHERE {}", if r.pct(50) { format!("id = {}", 1 + r.below(self.rows)) } else { format!("a = '{y}'") }),
                _ => format!("DELETE FROM w WHERE {c} = '{x}' AND id > 3"),
            },
            0 | 1 => format!("SELECT id FROM w ORDER BY {c}{down}, id{limit}"),
            2 => format!("SELECT id FROM w WHERE {c} {op} '{x}' ORDER BY id"),
            3 => format!("SELECT id FROM w WHERE {c} BETWEEN '{x}' AND '{y}' ORDER BY {c}, id{limit}"),
            4 | 5 => format!("SELECT id FROM w WHERE {c} {}LIKE '{}' ORDER BY id", r.word("||NOT "), r.word("X%|X%|%X|%X%|X_|_X|X").replace('X', &x)),
            6 => format!("SELECT x.id, y.id FROM w x JOIN w y ON x.a {op} y.{c} ORDER BY x.id, y.id LIMIT 300"),
            7 => format!("SELECT MIN(id), COUNT(*), GROUP_CONCAT(id ORDER BY id) FROM w GROUP BY {c} ORDER BY 1"),
            8 => "SELECT COUNT(DISTINCT a), COUNT(DISTINCT b), COUNT(DISTINCT a, b) FROM w".into(),
            9 => format!("SELECT id, a = b, STRCMP(a, b), LOCATE('{x}', a), INSTR(b, '{y}'), FIELD(a, '{x}', b), FIND_IN_SET(b, CONCAT_WS(',', a, '{y}')) FROM w ORDER BY id"),
            10 => format!("SELECT id, RANK() OVER (ORDER BY {c}{down}), DENSE_RANK() OVER (ORDER BY b, a), COUNT(*) OVER (PARTITION BY {c}) FROM w ORDER BY id"),
            11 => format!("SELECT id FROM w WHERE {c} {}IN ('{x}', '{y}', '{}') ORDER BY id", r.word("||NOT "), word(r, self.letters)),
            12 => format!("SELECT COUNT(*) FROM (SELECT a FROM w {} SELECT b FROM w) d", r.word("UNION|EXCEPT|INTERSECT")),
            13 => format!("SELECT GROUP_CONCAT(id ORDER BY id) FROM w WHERE {c} = (SELECT {}({c}) FROM w)", r.word("MIN|MAX")),
            14 => format!("SELECT id FROM w ORDER BY {c} COLLATE {}{down}, id", self.other),
            15 => format!("SELECT id FROM w WHERE a COLLATE {} {op} '{x}' OR b {op} a ORDER BY id", self.collation),
            _ => format!("SELECT w.id, u.n FROM w LEFT JOIN u ON u.a = w.{c} WHERE u.a IS NULL OR u.a >= '{x}' ORDER BY w.id"),
        };
        Query { sql, fold: false, ordered: true, write }
    }
}
