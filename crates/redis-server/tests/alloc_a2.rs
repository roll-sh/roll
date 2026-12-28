mod alloc;
#[global_allocator]
static ALLOC: search_painless::Counting<mimalloc::MiMalloc> = search_painless::Counting(mimalloc::MiMalloc);
#[test]
fn bench() { alloc::run("a2"); }
