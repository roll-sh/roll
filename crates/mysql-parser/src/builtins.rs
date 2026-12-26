//! The built-in functions that are no keywords of the grammar: which names they are, and the ones the
//! server itself turns into others when it parses them (as SHOW CREATE VIEW shows).

use crate::ast::*;
use crate::parser::{binary, call};

/// The name the server prints for a built-in function; `None` when `name` is none.
pub fn canonical(name: &str) -> Option<&'static str> {
    let lower = name.to_ascii_lowercase();
    let found = NAMES.binary_search(&lower.as_str()).ok().map(|i| NAMES[i])?;
    Some(match found {
        "atan2" => "atan",
        "ceil" => "ceiling",
        "character_length" => "char_length",
        "json_merge" => "json_merge_preserve",
        "lcase" => "lower",
        "octet_length" => "length",
        "power" => "pow",
        "sha1" => "sha",
        "ucase" => "upper",
        other => other,
    })
}

/// Whether the name in a tree is a built-in's: then it is printed without quotes, as some of them only
/// work so.
pub fn is_builtin(name: &str) -> bool {
    NAMES.binary_search(&name).is_ok() || KEYWORDS.contains(&name)
}

/// Those the grammar knows by a word, by the name they have in the tree.
const KEYWORDS: &[&str] = &[
    "ascii", "charset", "coalesce", "collation", "curdate", "current_user", "curtime", "database", "format",
    "geomcollection", "grouping", "hour", "if", "insert", "interval", "left", "linestring", "log", "microsecond", "minute",
    "month", "multilinestring", "multipoint", "multipolygon", "now", "point", "polygon", "quarter", "repeat", "replace",
    "reverse", "right", "row_count", "second", "substr", "sysdate", "time", "timestamp", "truncate", "user", "utc_date",
    "utc_time", "utc_timestamp", "week", "year",
];

/// A call of one. With another number of arguments than the rewritten function takes it stays as it
/// was written, for the engine to refuse by its own name.
pub fn rewrite(name: Ident, mut args: Vec<Expr>) -> ExprKind {
    let number = |n: u64| Expr { kind: ExprKind::Literal(Literal::Int(n)), span: name.span };
    match (name.name.as_str(), args.len()) {
        ("bin", 1) => {
            args.extend([number(10), number(2)]);
            call("conv", args)
        }
        ("oct", 1) => {
            args.extend([number(10), number(8)]);
            call("conv", args)
        }
        ("datediff", 2) => {
            let days = |e: Expr| Expr { span: e.span, kind: call("to_days", vec![e]) };
            let to = args.remove(1);
            binary(BinaryOp::Sub, days(args.remove(0)), days(to))
        }
        ("from_unixtime", 2) => {
            let format = args.remove(1);
            let time = Expr { span: args[0].span, kind: call("from_unixtime", args) };
            call("date_format", vec![time, format])
        }
        ("instr", 2) => {
            args.swap(0, 1);
            call("locate", args)
        }
        ("isnull", 1) => ExprKind::IsNull { expr: Box::new(args.remove(0)), not: false },
        ("weekofyear", 1) => {
            args.push(number(3));
            call("week", args)
        }
        _ => ExprKind::Func { name: ObjectName { schema: None, name }, args },
    }
}

/// Sorted. The server (8.4.13) knows each: a call of it is not its error 1305.
pub const NAMES: &[&str] = &[
    "abs", "acos", "addtime", "aes_decrypt", "aes_encrypt", "any_value", "asin", "atan", "atan2", "benchmark",
    "bin", "bin_to_uuid", "bit_count", "bit_length", "ceil", "ceiling", "char_length", "character_length",
    "coercibility", "compress", "concat", "concat_ws", "connection_id", "conv", "convert_tz", "cos", "cot",
    "crc32", "date_format", "datediff", "dayname", "dayofmonth", "dayofweek", "dayofyear", "degrees", "elt",
    "exp", "export_set", "extractvalue", "field", "find_in_set", "floor", "format_bytes", "format_pico_time",
    "found_rows", "from_base64", "from_days", "from_unixtime", "get_lock", "greatest", "gtid_subset",
    "gtid_subtract", "hex", "icu_version", "ifnull", "inet6_aton", "inet6_ntoa", "inet_aton", "inet_ntoa",
    "instr", "is_free_lock", "is_ipv4", "is_ipv4_compat", "is_ipv4_mapped", "is_ipv6", "is_used_lock",
    "is_uuid", "isnull", "json_array", "json_array_append", "json_array_insert", "json_contains",
    "json_contains_path", "json_depth", "json_extract", "json_insert", "json_keys", "json_length", "json_merge",
    "json_merge_patch", "json_merge_preserve", "json_object", "json_overlaps", "json_pretty", "json_quote",
    "json_remove", "json_replace", "json_schema_valid", "json_schema_validation_report", "json_search",
    "json_set", "json_storage_free", "json_storage_size", "json_type", "json_unquote", "json_valid", "last_day",
    "last_insert_id", "lcase", "least", "length", "ln", "load_file", "locate", "log10", "log2", "lower", "lpad",
    "ltrim", "make_set", "makedate", "maketime", "mbrcontains", "mbrcoveredby", "mbrcovers", "mbrdisjoint",
    "mbrequals", "mbrintersects", "mbroverlaps", "mbrtouches", "mbrwithin", "md5", "monthname", "name_const",
    "nullif", "oct", "octet_length", "ord", "period_add", "period_diff", "pi", "pow", "power",
    "ps_current_thread_id", "ps_thread_id", "quote", "radians", "rand", "random_bytes", "regexp_instr",
    "regexp_like", "regexp_replace", "regexp_substr", "release_all_locks", "release_lock", "roles_graphml",
    "round", "rpad", "rtrim", "sec_to_time", "sha", "sha1", "sha2", "sign", "sin", "sleep", "soundex",
    "source_pos_wait", "space", "sqrt", "st_area", "st_asbinary", "st_asgeojson", "st_astext", "st_aswkb",
    "st_aswkt", "st_buffer", "st_buffer_strategy", "st_centroid", "st_contains", "st_convexhull", "st_crosses",
    "st_difference", "st_dimension", "st_disjoint", "st_distance", "st_distance_sphere", "st_endpoint",
    "st_envelope", "st_equals", "st_exteriorring", "st_frechetdistance", "st_geohash", "st_geomcollfromtext",
    "st_geomcollfromtxt", "st_geomcollfromwkb", "st_geometrycollectionfromtext", "st_geometrycollectionfromwkb",
    "st_geometryfromtext", "st_geometryfromwkb", "st_geometryn", "st_geometrytype", "st_geomfromgeojson",
    "st_geomfromtext", "st_geomfromwkb", "st_hausdorffdistance", "st_interiorringn", "st_intersection",
    "st_intersects", "st_isclosed", "st_isempty", "st_issimple", "st_isvalid", "st_latfromgeohash",
    "st_latitude", "st_length", "st_linefromtext", "st_linefromwkb", "st_lineinterpolatepoint",
    "st_lineinterpolatepoints", "st_linestringfromtext", "st_linestringfromwkb", "st_longfromgeohash",
    "st_longitude", "st_makeenvelope", "st_mlinefromtext", "st_mlinefromwkb", "st_mpointfromtext",
    "st_mpointfromwkb", "st_mpolyfromtext", "st_mpolyfromwkb", "st_multilinestringfromtext",
    "st_multilinestringfromwkb", "st_multipointfromtext", "st_multipointfromwkb", "st_multipolygonfromtext",
    "st_multipolygonfromwkb", "st_numgeometries", "st_numinteriorring", "st_numinteriorrings", "st_numpoints",
    "st_overlaps", "st_pointatdistance", "st_pointfromgeohash", "st_pointfromtext", "st_pointfromwkb",
    "st_pointn", "st_polyfromtext", "st_polyfromwkb", "st_polygonfromtext", "st_polygonfromwkb", "st_simplify",
    "st_srid", "st_startpoint", "st_swapxy", "st_symdifference", "st_touches", "st_transform", "st_union",
    "st_validate", "st_within", "st_x", "st_y", "statement_digest", "statement_digest_text", "str_to_date",
    "strcmp", "subtime", "tan", "time_format", "time_to_sec", "timediff", "to_base64", "to_days", "to_seconds",
    "ucase", "uncompress", "uncompressed_length", "unhex", "unix_timestamp", "updatexml", "upper", "uuid",
    "uuid_short", "uuid_to_bin", "validate_password_strength", "version", "wait_for_executed_gtid_set",
    "weekday", "weekofyear", "yearweek",
];
