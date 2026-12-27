//! How long statements take to parse: `cargo run --release -p mysql-parser --example speed`.

use std::time::Instant;

use mysql_parser::{Mode, parse};

fn main() {
    let insert = format!("INSERT INTO t (a, b, c) VALUES (1, 'it''s a string', 2.5){}", ", (1, 'another string', NULL)".repeat(10_000));
    let laravel = "select * from `users` where `email` = ? and `users`.`deleted_at` is null order by `id` desc limit 1";
    let wordpress = include_str!("../tests/corpus/wordpress.sql");
    let long = wordpress.split("\n--;\n").max_by_key(|s| s.len()).unwrap_or_default();
    let deep = format!("SELECT {}1{}", "(1 + ".repeat(60), ")".repeat(60));
    for (what, sql, times) in
        [("one row by a key", laravel, 200_000), ("WordPress's longest", long, 50_000), ("10,001 rows", &insert, 50), ("60 deep", &deep, 20_000)]
    {
        let begun = Instant::now();
        for _ in 0..times {
            std::hint::black_box(parse(std::hint::black_box(sql.as_bytes()), &Mode::default())).expect("it parses");
        }
        let took = begun.elapsed() / times;
        let rate = sql.len() as f64 / took.as_secs_f64() / 1e6;
        println!("{what:20} {:>8} bytes  {took:>10.2?}  {rate:.0} MB/s", sql.len());
    }
}
