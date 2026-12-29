mod support;
use std::time::{Duration, Instant};
use support::Server;

#[global_allocator]
static ALLOCATOR: thread_heap::Counting<std::alloc::System> = thread_heap::Counting(std::alloc::System);

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn loops() {
    let s = Server::start().await;
    let mut c = s.connect(Some("test")).await;
    let around = |n: usize, what: &str| format!("{}{what} {}", "LOOP ".repeat(n), "END LOOP; ".repeat(n));
    for n in [1, 200] {
        println!("ROW {n}: {}", c.run(&format!("DROP PROCEDURE IF EXISTS p; DROP PROCEDURE IF EXISTS q; DROP FUNCTION IF EXISTS f; CREATE PROCEDURE p() BEGIN {} END; CREATE PROCEDURE q() BEGIN {} END; CREATE FUNCTION f() RETURNS INT BEGIN {} RETURN 1; END", around(n, "SELECT 1;"), around(n, "SET @n = 1;"), around(n, "SET @n = 1;"))).await.replace('\n', " / "));
        for (time, call) in [(0, "CALL p()"), (0, "CALL q()"), (0, "SELECT f()"), (1000, "SELECT f()"), (1000, "CALL q()")] {
            c.run(&format!("SET max_execution_time = {time}")).await;
            let killer = c.0.killer();
            let ends = tokio::spawn(async move {
                tokio::time::sleep(Duration::from_millis(if time == 0 { 500 } else { 5000 })).await;
                killer.kill_query();
                Instant::now()
            });
            let began = Instant::now();
            let said = tokio::time::timeout(Duration::from_secs(60), c.run(call)).await;
            let took = began.elapsed();
            let said = said.map_or("STILL RUNS".into(), |s| s.lines().last().unwrap_or("").to_string());
            let after = if ends.is_finished() { format!("{:?} after KILL", ends.await.unwrap().elapsed()) } else { ends.abort(); "before any KILL".into() };
            println!("ROW {n} deep, max_execution_time {time}, {call}: {said} | {took:.2?}, {after}");
        }
        println!("ROW then: {}", c.run("SELECT 2").await);
    }
}
