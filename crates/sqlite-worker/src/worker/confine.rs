//! What a worker can't do, whatever its SQLite is made to do: open a file, make a connection, start a program, reach another
//! process. It has a socket to rolld for its orders and one for each connection, and memory.

use crate::Limits;

/// First thing in the nursery: what its workers have from it. An error: something of it can't be had, and nothing may run.
pub fn begin(limits: &Limits) -> Result<(), String> {
    let failed = |what: &str| Err(format!("{what}: {}", std::io::Error::last_os_error()));
    unsafe {
        // Whatever rolld left open.
        #[cfg(target_os = "linux")]
        if libc::syscall(libc::SYS_close_range, 3, u32::MAX, 0) != 0 {
            // (Older kernels don't know it.)
            (3..4096).for_each(|fd| _ = libc::close(fd));
        }
        // When the node runs out of memory, the kernel ends a worker, not rolld. (Not fatal: some sandboxes don't have it.)
        #[cfg(target_os = "linux")]
        let _ = std::fs::write("/proc/self/oom_score_adj", "1000");
        // A crash ends the process at once. (Rust's own handler puts this back only when it's called, which `lock` doesn't let it:
        // the crash would happen again and again.)
        for signal in [libc::SIGSEGV, libc::SIGBUS] {
            libc::signal(signal, libc::SIG_DFL);
        }
        // rolld says when they end, by its socket: a signal to everything of its service, or a terminal's, isn't for them.
        for signal in [libc::SIGTERM, libc::SIGINT, libc::SIGHUP] {
            libc::signal(signal, libc::SIG_IGN);
        }
        // nobody
        if libc::geteuid() == 0 && (libc::setgroups(0, std::ptr::null()) != 0 || libc::setgid(65534) != 0 || libc::setuid(65534) != 0 || libc::setuid(0) == 0) {
            return failed("it can't give up root's rights (that takes CAP_SETUID and CAP_SETGID; or run roll as another user)");
        }
        #[cfg(target_os = "linux")]
        libc::prctl(libc::PR_SET_DUMPABLE, 0);
        // SQLite's memory. Large blocks are mapped each, and go back when they're freed. (Left alone it stops that after the first large
        // ones, and keeps up to 64 MB at the end of each arena, which nobody counts. With 1 MB instead of these 128 KB, values just below that left
        // up to 106 MB of holes.)
        #[cfg(target_env = "gnu")]
        for (what, n) in [(libc::M_ARENA_MAX, 4), (libc::M_MMAP_THRESHOLD, 128 << 10), (libc::M_TRIM_THRESHOLD, 4 << 20)] {
            libc::mallopt(what, n);
        }
        // rolld's own work comes first.
        libc::setpriority(libc::PRIO_PROCESS as _, 0, 5);
        // rolld looks at what a worker really holds while it works, and ends one that takes too much ([`crate::process`]). This holds until it
        // has looked. It counts addresses that may be written to, not memory in use: rolld's allocator takes 32 MB of them for each thread.
        // (Linux counts the threads' stacks as data, used or not, and whatever the program around this has reserved before it got
        // here: an allocator's first arena can be a gigabyte. gVisor doesn't know the limit: only a test on Linux sees it wrong.)
        let stacks = limits.servers() as u64 * super::STACK as u64;
        let more = 2 * limits.memory_bytes + (256 << 20) + limits.servers() as u64 * (32 << 20) + stacks;
        let memory = counted("VmData").unwrap_or(0) + more;
        // (Addresses are also taken by what is only reserved: the stacks, the allocators' arenas.)
        let space = counted("VmSize").unwrap_or(4 << 30) + more + (3 << 30);
        for (what, most) in [(libc::RLIMIT_CORE, 0), (libc::RLIMIT_FSIZE, 0), (libc::RLIMIT_NOFILE, 256), (libc::RLIMIT_DATA, memory), (libc::RLIMIT_AS, space)] {
            let mut l = libc::rlimit { rlim_cur: 0, rlim_max: 0 };
            // (One that is lower already can't be raised, nor needs to be.)
            if libc::getrlimit(what, &mut l) != 0 {
                return failed("its limits can't be read");
            }
            l.rlim_max = l.rlim_max.min(most as _);
            l.rlim_cur = l.rlim_max;
            if libc::setrlimit(what, &l) != 0 {
                return failed("its limits can't be set");
            }
        }
    }
    Ok(())
}

/// Bytes of this process that the system counts as `what` already.
fn counted(what: &str) -> Option<u64> {
    let status = std::fs::read_to_string("/proc/self/status").ok()?;
    let kb = status.lines().find_map(|l| l.strip_prefix(what)?.strip_prefix(':')?.trim().strip_suffix("kB"))?;
    Some(kb.trim().parse::<u64>().ok()? << 10)
}

/// First thing in a worker: it ends when the nursery does. False: that has happened already.
pub fn end_with(nursery: u32) -> bool {
    #[cfg(target_os = "linux")]
    unsafe {
        libc::prctl(libc::PR_SET_PDEATHSIG, libc::SIGKILL);
    }
    unsafe { libc::getppid() as u32 == nursery }
}

/// From here on only what `ALLOWED` lists, for every thread there is: no process and no thread comes after it. False: the kernel
/// refused, and the worker must not run.
#[cfg(target_os = "linux")]
pub fn lock() -> bool {
    use libc::{BPF_ABS, BPF_JEQ, BPF_JMP, BPF_JSET, BPF_K, BPF_LD, BPF_RET, BPF_W, sock_filter, sock_fprog};

    #[cfg(target_arch = "x86_64")]
    const ARCH: u32 = 0xc000_003e;
    #[cfg(target_arch = "aarch64")]
    const ARCH: u32 = 0xc000_00b7;
    const ALLOW: u32 = 0x7fff_0000;
    const KILL: u32 = 0x8000_0000;
    const ERRNO: u32 = 0x0005_0000;
    const ALLOWED: [libc::c_long; 35] = [
        libc::SYS_read, libc::SYS_write, libc::SYS_readv, libc::SYS_writev, libc::SYS_recvmsg, libc::SYS_sendmsg, libc::SYS_recvfrom, libc::SYS_sendto, libc::SYS_close, libc::SYS_shutdown,
        libc::SYS_munmap, libc::SYS_mremap, libc::SYS_madvise, libc::SYS_brk, libc::SYS_futex, libc::SYS_rt_sigprocmask, libc::SYS_rt_sigreturn, libc::SYS_sigaltstack, libc::SYS_set_robust_list, libc::SYS_rseq,
        libc::SYS_exit, libc::SYS_exit_group, libc::SYS_sched_yield, libc::SYS_sched_getaffinity, libc::SYS_clock_gettime, libc::SYS_clock_nanosleep, libc::SYS_nanosleep, libc::SYS_gettimeofday, libc::SYS_getrandom,
        libc::SYS_gettid, libc::SYS_getpid, libc::SYS_restart_syscall, libc::SYS_membarrier, libc::SYS_getppid, libc::SYS_set_tid_address,
    ];
    let load = |at: u32| sock_filter { code: (BPF_LD | BPF_W | BPF_ABS) as u16, jt: 0, jf: 0, k: at };
    let jump = |how: u32, k: u32, jt: u8, jf: u8| sock_filter { code: (BPF_JMP | how | BPF_K) as u16, jt, jf, k };
    let ret = |k: u32| sock_filter { code: (BPF_RET | BPF_K) as u16, jt: 0, jf: 0, k };
    // `seccomp_data`: the call's number, the architecture, the instruction pointer, six arguments of 8 bytes.
    let argument = |i: u32| load(16 + 8 * i);
    let denied = ret(ERRNO | libc::EPERM as u32);

    let mut f = vec![load(4), jump(BPF_JEQ, ARCH, 1, 0), ret(KILL), load(0)];
    // Memory, but never to run code in, and none that is called shared: no limit counts that, nor does who looks at what this process holds.
    let (code, shared) = (libc::PROT_EXEC as u32, libc::MAP_SHARED as u32);
    f.extend([jump(BPF_JEQ, libc::SYS_mmap as u32, 0, 6), argument(2), jump(BPF_JSET, code, 2, 0), argument(3), jump(BPF_JSET, shared, 0, 1), denied, ret(ALLOW)]);
    f.extend([jump(BPF_JEQ, libc::SYS_mprotect as u32, 0, 4), argument(2), jump(BPF_JSET, code, 0, 1), denied, ret(ALLOW)]);
    for call in ALLOWED {
        f.extend([jump(BPF_JEQ, call as u32, 0, 1), ret(ALLOW)]);
    }
    f.push(denied);
    let program = sock_fprog { len: f.len() as u16, filter: f.as_mut_ptr() };
    // SECCOMP_SET_MODE_FILTER, for every thread there is (SECCOMP_FILTER_FLAG_TSYNC).
    unsafe { libc::prctl(libc::PR_SET_NO_NEW_PRIVS, 1, 0, 0, 0) == 0 && libc::syscall(libc::SYS_seccomp, 1, 1, &program) == 0 }
}

/// Development only: roll runs tenants' databases on Linux.
#[cfg(not(target_os = "linux"))]
pub fn lock() -> bool {
    true
}
