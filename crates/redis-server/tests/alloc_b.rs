mod alloc;
#[global_allocator]
static ALLOC: search_painless::Counting<budget::thread::Counting<mimalloc::MiMalloc>> = search_painless::Counting(budget::thread::Counting(mimalloc::MiMalloc));
#[test]
fn bench() { alloc::run("b"); }
