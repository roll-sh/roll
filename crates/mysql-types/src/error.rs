//! Errors and warnings as a MySQL client sees them: a code, an SQLSTATE and a message.

use std::fmt;
use std::sync::Arc;

/// An error a statement ends with.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Error {
    pub code: u16,
    pub message: String,
    /// What SIGNAL said of it, when it isn't an error of the server's own.
    pub signal: Option<Arc<Signal>>,
}

/// A condition of SIGNAL's: its SQLSTATE and the items it was given (`TABLE_NAME`), by name.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Signal {
    pub state: [u8; 5],
    pub items: Vec<(&'static str, String)>,
}

impl Signal {
    fn state(&self) -> &str {
        // The parser takes digits and capitals alone.
        std::str::from_utf8(&self.state).unwrap_or("HY000")
    }
}

pub type Result<T, E = Error> = std::result::Result<T, E>;

impl Error {
    pub fn new(code: u16, message: impl Into<String>) -> Error {
        Error { code, message: message.into(), signal: None }
    }

    /// 1235: what roll doesn't do yet. Never answer wrongly instead.
    pub fn unsupported(what: impl fmt::Display) -> Error {
        Error::new(1235, format!("This version of MySQL doesn't yet support '{what}'"))
    }

    /// It isn't about a value but about the statement, which ends with it: no memory left, KILL, a time
    /// limit. Whoever answers something else for a wrong value hands this one on.
    pub fn ends_statement(&self) -> bool {
        self.code == 1041 || self.is_interrupt()
    }

    /// KILL, or a time limit: nothing of the statement goes on.
    pub fn is_interrupt(&self) -> bool {
        matches!(self.code, 1317 | 1927 | 3024)
    }

    /// The five characters clients read beside the code.
    pub fn sqlstate(&self) -> &str {
        self.signal.as_ref().map_or(sqlstate(self.code), |s| s.state())
    }
}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "ERROR {} ({}): {}", self.code, self.sqlstate(), self.message)
    }
}

impl std::error::Error for Error {}

/// The SQLSTATE of a server error code, where it isn't the general `HY000`.
pub fn sqlstate(code: u16) -> &'static str {
    match code {
        1022 | 1048 | 1052 | 1062 | 1169 | 1216 | 1217 | 1451 | 1452 | 1557 | 1586 | 1761 | 1762 => "23000",
        1040 | 1042 | 1043 | 1047 | 1053 | 1080 | 1081 | 1152..=1161 | 1184 | 1189 | 1190 | 1218 => "08S01",
        1045 | 1698 | 1873 => "28000",
        1046 => "3D000",
        1050 => "42S01",
        1051 | 1109 | 1146 => "42S02",
        1054 | 1247 => "42S22",
        1060 => "42S21",
        1082 => "42S12",
        1179 | 1207 => "25000",
        1568 => "25001",
        1136 => "21S01",
        1222 | 1241 | 1242 => "21000",
        1213 | 1614 => "40001",
        1264 | 1690 => "22003",
        1292 | 1367 => "22007",
        3156 | 3903 => "22018",
        1441 => "22008",
        1265 | 3751 => "01000",
        1303 => "2F003",
        1317 => "70100",
        1312 | 1314 | 1336 | 1415 => "0A000",
        1325 | 1326 => "24000",
        1339 => "20000",
        1645 => "0K000",
        1329 => "02000",
        1365 => "22012",
        1401 => "XAE03",
        1406 | 3907 => "22001",
        1416 | 3037 | 3669 | 3752 | 3904 => "22003",
        3665 | 3966 => "22035",
        3666 => "2203F",
        3967 => "22034",
        3140 | 3141 | 3144 | 3146 | 3157 | 3158 | 3853 => "22032",
        1792 => "25006",
        1044 | 1049 | 1055..=1057 | 1059 | 1061 | 1063..=1075 | 1083 | 1084 | 1089..=1091 | 1101..=1104 | 1106 | 1107
        | 1110 | 1112 | 1113 | 1115 | 1118 | 1120 | 1121 | 1131..=1133 | 1138..=1145 | 1147..=1149 | 1162..=1164
        | 1166..=1168 | 1170..=1173 | 1176..=1178 | 1203 | 1211 | 1226..=1228 | 1230..=1232 | 1234 | 1235 | 1239 | 1248
        | 1250 | 1252 | 1253 | 1280 | 1281 | 1286 | 1304 | 1305 | 1308..=1310 | 1313 | 1315 | 1318 | 1322..=1324 | 1327
        | 1330..=1333 | 1337 | 1338 | 1370 | 1403 | 1407 | 1410 | 1413 | 1414 | 1425..=1427 | 1437 | 1439 | 1453 | 1458 | 1460
        | 1461 | 1463 | 1582..=1585 | 1630 | 1701 | 3057 | 3143 | 3149 | 3153 | 3154 | 3165 | 3630 | 3667 | 4163 => "42000",
        _ => "HY000",
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Level {
    Note,
    Warning,
    Error,
}

/// A row of `SHOW WARNINGS`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Warning {
    pub level: Level,
    pub code: u16,
    pub message: String,
    /// As [`Error::signal`].
    pub signal: Option<Arc<Signal>>,
}

impl Warning {
    /// As [`Error::sqlstate`].
    pub fn sqlstate(&self) -> &str {
        self.signal.as_ref().map_or(sqlstate(self.code), |s| s.state())
    }
}

/// What a statement warned of. It keeps `max_error_count` of them and counts them all.
#[derive(Clone, Debug)]
pub struct Warnings {
    pub kept: Vec<Warning>,
    pub count: u64,
    pub max: usize,
}

impl Default for Warnings {
    fn default() -> Self {
        Warnings { kept: Vec::new(), count: 0, max: 1024 }
    }
}

impl Warnings {
    pub fn push(&mut self, level: Level, code: u16, message: impl Into<String>) {
        self.add(Warning { level, code, message: message.into(), signal: None });
    }

    pub fn add(&mut self, w: Warning) {
        self.count += 1;
        if self.kept.len() < self.max {
            self.kept.push(w);
        }
    }

    pub fn warn(&mut self, code: u16, message: impl Into<String>) {
        self.push(Level::Warning, code, message);
    }

    pub fn clear(&mut self) {
        self.kept.clear();
        self.count = 0;
    }
}
