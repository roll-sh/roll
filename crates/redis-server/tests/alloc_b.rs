mod alloc;
#[global_allocator]
static ALLOC: thread_heap::Counting<mimalloc::MiMalloc> = thread_heap::Counting(mimalloc::MiMalloc);
#[test]
fn bench() { alloc::run("b"); }
