//! What a worker can't do, whatever its SQLite is made to do: open a file, make a connection, start a program, reach another
//! process. It has a socket to rolld for its orders and one for each connection, and memory.

use crate::Limits;

/// First thing in the nursery: what its workers have from it.
pub fn begin(limits: &Limits) {
    unsafe {
        // Whatever rolld left open.
        #[cfg(target_os = "linux")]
        libc::syscall(libc::SYS_close_range, 3, u32::MAX, 0);
        if libc::geteuid() == 0 {
            // nobody
            libc::setgroups(0, std::ptr::null());
            libc::setgid(65534);
            libc::setuid(65534);
        }
        #[cfg(target_os = "linux")]
        libc::prctl(libc::PR_SET_DUMPABLE, 0);
        #[cfg(target_env = "gnu")]
        libc::mallopt(libc::M_ARENA_MAX, 4);
        // rolld's own work comes first.
        libc::setpriority(libc::PRIO_PROCESS as _, 0, 5);
        // SQLite keeps to `heap_bytes` by itself. This holds if it doesn't.
        let memory = 2 * (limits.heap_bytes + limits.cache_bytes + limits.stage_bytes) + (256 << 20);
        // (gVisor doesn't know RLIMIT_DATA. Addresses are also taken by what is only reserved: the stacks, the allocators' arenas.)
        let space = mapped() + memory + (3 << 30);
        for (what, most) in [(libc::RLIMIT_CORE, 0), (libc::RLIMIT_FSIZE, 0), (libc::RLIMIT_NOFILE, 256), (libc::RLIMIT_DATA, memory), (libc::RLIMIT_AS, space)] {
            let l = libc::rlimit { rlim_cur: most as _, rlim_max: most as _ };
            libc::setrlimit(what, &l);
        }
    }
}

/// Bytes of addresses in use: the program itself, mostly.
fn mapped() -> u64 {
    let statm = std::fs::read_to_string("/proc/self/statm").unwrap_or_default();
    statm.split(' ').next().and_then(|pages| pages.parse::<u64>().ok()).unwrap_or(1 << 20) * 4096
}

/// First thing in a worker: it ends when the nursery does. False: that has happened already.
pub fn end_with(nursery: u32) -> bool {
    #[cfg(target_os = "linux")]
    unsafe {
        libc::prctl(libc::PR_SET_PDEATHSIG, libc::SIGKILL);
    }
    unsafe { libc::getppid() as u32 == nursery }
}

/// From here on only what `ALLOWED` lists. False: the kernel refused, and the worker must not run.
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
    // Memory, but never to run code in.
    for call in [libc::SYS_mmap, libc::SYS_mprotect] {
        f.extend([jump(BPF_JEQ, call as u32, 0, 4), argument(2), jump(BPF_JSET, libc::PROT_EXEC as u32, 0, 1), denied, ret(ALLOW)]);
    }
    // Threads, but no processes.
    f.extend([jump(BPF_JEQ, libc::SYS_clone as u32, 0, 4), argument(0), jump(BPF_JSET, libc::CLONE_THREAD as u32, 1, 0), denied, ret(ALLOW)]);
    // (Its flags are in memory, where a filter can't look: libc uses `clone` when there's no `clone3`.)
    f.extend([jump(BPF_JEQ, libc::SYS_clone3 as u32, 0, 1), ret(ERRNO | libc::ENOSYS as u32)]);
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
