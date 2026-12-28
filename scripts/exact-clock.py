# The example reads /proc/thread-self/schedstat, which moves once a tick (1 to 4 ms). The same time from the exact clock.
import re, sys
p = sys.argv[1]; t = open(p).read()
new = '''fn cpu_ns() -> u64 {
    #[repr(C)]
    struct Time(i64, i64);
    unsafe extern "C" {
        fn clock_gettime(id: i32, to: *mut Time) -> i32;
    }
    let mut t = Time(0, 0);
    // CLOCK_THREAD_CPUTIME_ID
    assert_eq!(unsafe { clock_gettime(3, &mut t) }, 0);
    t.0 as u64 * 1_000_000_000 + t.1 as u64
}
'''
t, n = re.subn(r"fn cpu_ns\(\) -> u64 \{.*?\n\}\n", lambda _: new, t, flags=re.S)
t, k = re.subn(r"\{best:>8\.1\}", "{best:>9.3}", t)
assert (n, k) == (1, 2), (n, k)
open(p, "w").write(t)
