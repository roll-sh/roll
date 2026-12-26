//! roll's file watcher for a check: `roll-watch <report> <root> <setup> <run>`.
//!
//! Runs `sh -c <setup>` (when not empty), then `sh -c <run>`, and writes which paths under
//! `<root>` they read, listed and looked for (docs/code/proofs.md). It installs a seccomp filter
//! whose file and network calls the kernel hands to this process first (user notification): it
//! notes the path and lets the call go on. It needs no capability, and nothing it watches is
//! changed.
//!
//! No libc and no std: roll-ci-watch's build script compiles this one file for Linux and embeds
//! it. Whatever it can't follow it says in the report (`x`), and roll then takes no proof from
//! the run. It must never stop the job: when watching can't start, the job runs unwatched.
//!
//! The report: `roll-watch 1\n`, records `<kind><path or text>\0`, and `.` as the last byte.
//! Kinds: `r` read, `s` looked at (its metadata, or that it exists), `l` listed, `m` looked for
//! and missing, `n` a network address, `x` why the report is incomplete, `e` the shell couldn't
//! start (its errno).
#![no_std]
#![no_main]
#![allow(static_mut_refs, suspicious_runtime_symbol_definitions)]

use core::arch::{asm, global_asm};

#[panic_handler]
fn panic(_: &core::panic::PanicInfo<'_>) -> ! {
    exit(125)
}

/// core is compiled to unwind; nothing here does.
#[unsafe(no_mangle)]
extern "C" fn rust_eh_personality() {}
#[unsafe(no_mangle)]
extern "C" fn _Unwind_Resume() -> ! {
    exit(125)
}

// The compiler emits calls to these; written so that it can't turn them into themselves.
#[unsafe(no_mangle)]
unsafe extern "C" fn memcpy(d: *mut u8, s: *const u8, n: usize) -> *mut u8 {
    let mut i = 0;
    while i < n {
        unsafe { d.add(i).write_volatile(s.add(i).read()) };
        i += 1;
    }
    d
}
#[unsafe(no_mangle)]
unsafe extern "C" fn memmove(d: *mut u8, s: *const u8, n: usize) -> *mut u8 {
    if (d as usize) <= (s as usize) {
        return unsafe { memcpy(d, s, n) };
    }
    let mut i = n;
    while i > 0 {
        i -= 1;
        unsafe { d.add(i).write_volatile(s.add(i).read()) };
    }
    d
}
#[unsafe(no_mangle)]
unsafe extern "C" fn memset(d: *mut u8, c: i32, n: usize) -> *mut u8 {
    let mut i = 0;
    while i < n {
        unsafe { d.add(i).write_volatile(c as u8) };
        i += 1;
    }
    d
}
#[unsafe(no_mangle)]
unsafe extern "C" fn memcmp(a: *const u8, b: *const u8, n: usize) -> i32 {
    let mut i = 0;
    while i < n {
        let (x, y) = unsafe { (a.add(i).read_volatile(), b.add(i).read_volatile()) };
        if x != y {
            return x as i32 - y as i32;
        }
        i += 1;
    }
    0
}
#[unsafe(no_mangle)]
unsafe extern "C" fn bcmp(a: *const u8, b: *const u8, n: usize) -> i32 {
    unsafe { memcmp(a, b, n) }
}
#[unsafe(no_mangle)]
unsafe extern "C" fn strlen(p: *const u8) -> usize {
    let mut n = 0;
    while unsafe { p.add(n).read_volatile() } != 0 {
        n += 1;
    }
    n
}

#[cfg(target_arch = "x86_64")]
global_asm!(".globl _start", "_start:", "xor ebp, ebp", "mov rdi, rsp", "and rsp, -16", "call {m}", "ud2", m = sym start);
#[cfg(target_arch = "aarch64")]
global_asm!(".globl _start", "_start:", "mov x29, xzr", "mov x30, xzr", "mov x0, sp", "bl {m}", "brk #1", m = sym start);

#[cfg(target_arch = "x86_64")]
mod nr {
    pub const ARCH: u32 = 0xC000_003E;
    pub const READ: usize = 0;
    pub const WRITE: usize = 1;
    pub const CLOSE: usize = 3;
    pub const MMAP: usize = 9;
    pub const IOCTL: usize = 16;
    pub const CLONE: usize = 56;
    pub const WAIT4: usize = 61;
    pub const PRCTL: usize = 157;
    pub const GETEUID: usize = 107;
    pub const EXIT_GROUP: usize = 231;
    pub const PPOLL: usize = 271;
    pub const PIPE2: usize = 293;
    pub const PROCESS_VM_READV: usize = 310;
    pub const SECCOMP: usize = 317;
    // Watched, by where their path is.
    pub const EXECVE: usize = 59;
    pub const OPENAT: usize = 257;
    pub const NEWFSTATAT: usize = 262;
    pub const UNLINKAT: usize = 263;
    pub const RENAMEAT: usize = 264;
    pub const LINKAT: usize = 265;
    pub const READLINKAT: usize = 267;
    pub const FACCESSAT: usize = 269;
    pub const RENAMEAT2: usize = 316;
    pub const EXECVEAT: usize = 322;
    pub const STATX: usize = 332;
    pub const GETDENTS64: usize = 217;
    pub const CONNECT: usize = 42;
    pub const SENDTO: usize = 44;
    pub const SENDMSG: usize = 46;
    pub const SENDMMSG: usize = 307;
    pub const TRUNCATE: usize = 76;
    pub const CHDIR: usize = 80;
    // x86-64 keeps the calls that came before their `at` forms.
    pub const OPEN: usize = 2;
    pub const STAT: usize = 4;
    pub const LSTAT: usize = 6;
    pub const ACCESS: usize = 21;
    pub const GETDENTS: usize = 78;
    pub const RENAME: usize = 82;
    pub const CREAT: usize = 85;
    pub const LINK: usize = 86;
    pub const UNLINK: usize = 87;
    pub const READLINK: usize = 89;
    pub const OLD: [usize; 10] = [OPEN, STAT, LSTAT, ACCESS, GETDENTS, RENAME, CREAT, LINK, UNLINK, READLINK];
}
#[cfg(target_arch = "aarch64")]
mod nr {
    pub const ARCH: u32 = 0xC000_00B7;
    pub const READ: usize = 63;
    pub const WRITE: usize = 64;
    pub const CLOSE: usize = 57;
    pub const MMAP: usize = 222;
    pub const IOCTL: usize = 29;
    pub const CLONE: usize = 220;
    pub const WAIT4: usize = 260;
    pub const PRCTL: usize = 167;
    pub const GETEUID: usize = 175;
    pub const EXIT_GROUP: usize = 94;
    pub const PPOLL: usize = 73;
    pub const PIPE2: usize = 59;
    pub const PROCESS_VM_READV: usize = 270;
    pub const SECCOMP: usize = 277;
    pub const EXECVE: usize = 221;
    pub const OPENAT: usize = 56;
    pub const NEWFSTATAT: usize = 79;
    pub const UNLINKAT: usize = 35;
    pub const RENAMEAT: usize = 38;
    pub const LINKAT: usize = 37;
    pub const READLINKAT: usize = 78;
    pub const FACCESSAT: usize = 48;
    pub const RENAMEAT2: usize = 276;
    pub const EXECVEAT: usize = 281;
    pub const STATX: usize = 291;
    pub const GETDENTS64: usize = 61;
    pub const CONNECT: usize = 203;
    pub const SENDTO: usize = 206;
    pub const SENDMSG: usize = 211;
    pub const SENDMMSG: usize = 269;
    pub const TRUNCATE: usize = 45;
    pub const CHDIR: usize = 49;
    pub const OLD: [usize; 0] = [];
}
const PIDFD_OPEN: usize = 434;
const OPENAT2: usize = 437;
const FACCESSAT2: usize = 439;
const IO_URING_SETUP: usize = 425;

const WATCHED: [usize; 20] = [
    nr::OPENAT,
    nr::NEWFSTATAT,
    nr::STATX,
    nr::READLINKAT,
    nr::FACCESSAT,
    FACCESSAT2,
    OPENAT2,
    nr::GETDENTS64,
    nr::EXECVE,
    nr::EXECVEAT,
    nr::UNLINKAT,
    nr::RENAMEAT,
    nr::RENAMEAT2,
    nr::LINKAT,
    nr::TRUNCATE,
    nr::CHDIR,
    nr::CONNECT,
    nr::SENDMSG,
    nr::SENDMMSG,
    nr::SENDTO,
];

const ENOENT: isize = -2;
const EFAULT: isize = -14;
const AT_FDCWD: i32 = -100;
const O_CLOEXEC: usize = 0o2000000;
const O_CREAT: u64 = 0o100;
const O_PATH: u64 = 0o10000000;
const S_IFMT: u16 = 0o170000;
const S_IFLNK: u16 = 0o120000;
const S_IFDIR: u16 = 0o040000;

#[cfg(target_arch = "x86_64")]
#[inline]
unsafe fn sys(n: usize, a: [usize; 6]) -> isize {
    let r: isize;
    unsafe { asm!("syscall", inlateout("rax") n as isize => r, in("rdi") a[0], in("rsi") a[1], in("rdx") a[2], in("r10") a[3], in("r8") a[4], in("r9") a[5], out("rcx") _, out("r11") _, options(nostack)) };
    r
}
#[cfg(target_arch = "aarch64")]
#[inline]
unsafe fn sys(n: usize, a: [usize; 6]) -> isize {
    let r: isize;
    unsafe { asm!("svc 0", in("x8") n, inlateout("x0") a[0] as isize => r, in("x1") a[1], in("x2") a[2], in("x3") a[3], in("x4") a[4], in("x5") a[5], options(nostack)) };
    r
}

fn exit(code: i32) -> ! {
    loop {
        unsafe { sys(nr::EXIT_GROUP, [code as usize, 0, 0, 0, 0, 0]) };
    }
}

/// Memory the kernel fills in as it's touched.
fn map(bytes: usize) -> *mut u8 {
    let r = unsafe { sys(nr::MMAP, [0, bytes, 3, 0x4022, usize::MAX, 0]) };
    if r < 0 && r > -4096 { exit(125) } else { r as *mut u8 }
}

fn write_all(fd: i32, mut b: &[u8]) -> bool {
    while !b.is_empty() {
        let r = unsafe { sys(nr::WRITE, [fd as usize, b.as_ptr() as usize, b.len(), 0, 0, 0]) };
        if r == -4 {
            continue;
        }
        if r <= 0 {
            return false;
        }
        b = &b[r as usize..];
    }
    true
}

/// A set of 64-bit hashes, never full past half of its room.
struct Set {
    at: *mut u64,
    mask: usize,
    len: usize,
}

impl Set {
    fn new(bits: u32) -> Set {
        Set { at: map(8 << bits) as *mut u64, mask: (1 << bits) - 1, len: 0 }
    }

    fn has(&self, h: u64) -> bool {
        let mut i = h as usize & self.mask;
        loop {
            match unsafe { self.at.add(i).read() } {
                0 => return false,
                x if x == h => return true,
                _ => i = (i + 1) & self.mask,
            }
        }
    }

    /// Whether `h` is new. A full set takes nothing: everything is then new.
    fn add(&mut self, h: u64) -> bool {
        let mut i = h as usize & self.mask;
        loop {
            match unsafe { self.at.add(i).read() } {
                0 => {
                    if self.len <= self.mask / 2 {
                        unsafe { self.at.add(i).write(h) };
                        self.len += 1;
                    }
                    return true;
                }
                x if x == h => return false,
                _ => i = (i + 1) & self.mask,
            }
        }
    }
}

fn hash(seed: u8, parts: &[&[u8]]) -> u64 {
    let mut h: u64 = 0xcbf2_9ce4_8422_2325 ^ seed as u64;
    for p in parts {
        for b in *p {
            h = (h ^ *b as u64).wrapping_mul(0x0000_0100_0000_01b3);
        }
        h = (h ^ 0xff).wrapping_mul(0x0000_0100_0000_01b3);
    }
    // Low bits pick the slot: fold the high ones in. 0 marks an empty slot.
    h ^= h >> 32;
    if h == 0 { 1 } else { h }
}

const PATH: usize = 4096;

/// A path being built, at most [`PATH`] bytes; past it `over`.
struct Buf {
    b: [u8; PATH + 1],
    n: usize,
    over: bool,
}

impl Buf {
    const fn new() -> Buf {
        Buf { b: [0; PATH + 1], n: 0, over: false }
    }
    fn clear(&mut self) {
        self.n = 0;
        self.over = false;
    }
    fn push(&mut self, s: &[u8]) {
        if self.n + s.len() > PATH {
            self.over = true;
            return;
        }
        self.b[self.n..self.n + s.len()].copy_from_slice(s);
        self.n += s.len();
    }
    fn get(&self) -> &[u8] {
        &self.b[..self.n]
    }
    /// NUL-terminated, for the kernel.
    fn c(&mut self) -> usize {
        self.b[self.n] = 0;
        self.b.as_ptr() as usize
    }
}

/// What the watched jobs did so far.
struct Watch {
    root: &'static [u8],
    out: *mut u8,
    len: usize,
    /// Calls already followed; records already written; paths known to be real directories.
    seen: Set,
    said: Set,
    dirs: Set,
    /// During the setup: its network use isn't noted.
    setup: bool,
}

/// The report's room: past it the report says it's incomplete.
const OUT: usize = 48 << 20;

struct Bufs {
    base: Buf,
    path: Buf,
    res: Buf,
    rest: Buf,
    link: Buf,
}
static mut B: Bufs = Bufs { base: Buf::new(), path: Buf::new(), res: Buf::new(), rest: Buf::new(), link: Buf::new() };

#[derive(Clone, Copy, PartialEq)]
enum What {
    /// Its contents (or its directory entry): what `r` means.
    Read,
    /// Its metadata, or whether it's there.
    Look,
}

impl Watch {
    fn say(&mut self, kind: u8, text: &[u8]) {
        if !self.said.add(hash(kind, &[text])) {
            return;
        }
        // Room for the last word is kept.
        if self.len + text.len() + 2 > OUT - 64 {
            if self.said.add(hash(b'x', &[b"full"])) {
                self.raw(b'x', b"it touched too many files to follow");
            }
            return;
        }
        self.raw(kind, text);
    }

    fn raw(&mut self, kind: u8, text: &[u8]) {
        unsafe {
            self.out.add(self.len).write(kind);
            core::ptr::copy_nonoverlapping(text.as_ptr(), self.out.add(self.len + 1), text.len());
            self.out.add(self.len + 1 + text.len()).write(0);
        }
        self.len += text.len() + 2;
    }

    fn lost(&mut self, why: &[u8]) {
        self.say(b'x', why);
    }

    /// Note `path` when it's under the root, as the root's own relative path.
    fn note(&mut self, kind: u8, path: &[u8]) {
        if let Some(r) = path.strip_prefix(self.root) {
            if r.is_empty() {
                self.say(kind, b"");
            } else if r[0] == b'/' {
                self.say(kind, &r[1..]);
            }
        }
    }

    /// Follow a path a job named: `base` (its directory, when it isn't absolute) and `path`,
    /// both in [`B`]. Every symlink on the way is a read of it; the end is noted as `what`.
    fn follow(&mut self, what: What, nofollow: bool) {
        let b = unsafe { &mut B };
        if b.path.over || b.base.over {
            return self.lost(b"a path longer than it can follow");
        }
        let absolute = b.path.get().first() == Some(&b'/');
        let key = hash(what as u8 * 2 + nofollow as u8, &[if absolute { b"" } else { b.base.get() }, b.path.get()]);
        if self.seen.has(key) {
            return;
        }
        b.res.clear();
        b.rest.clear();
        if !absolute {
            // The kernel's own name for the directory: already resolved.
            b.res.push(b.base.get());
            if b.res.get() == b"/" {
                b.res.clear();
            }
        }
        b.rest.push(b.path.get());
        let mut links = 0;
        let mut at = 0;
        let mut dir = true;
        loop {
            while at < b.rest.n && b.rest.b[at] == b'/' {
                at += 1;
            }
            if at >= b.rest.n {
                break;
            }
            let from = at;
            while at < b.rest.n && b.rest.b[at] != b'/' {
                at += 1;
            }
            let last = b.rest.b[at..b.rest.n].iter().all(|c| *c == b'/');
            let slash = at < b.rest.n;
            let (from, to) = (from, at);
            if &b.rest.b[from..to] == b"." {
                continue;
            }
            if &b.rest.b[from..to] == b".." {
                while b.res.n > 0 && b.res.b[b.res.n - 1] != b'/' {
                    b.res.n -= 1;
                }
                b.res.n = b.res.n.saturating_sub(1);
                dir = true;
                continue;
            }
            b.res.push(b"/");
            let part = &b.rest.b[from..to];
            b.res.push(part);
            if b.res.over {
                return self.lost(b"a path longer than it can follow");
            }
            // The kernel's own files: a process's directories there would name files roll
            // couldn't.
            if b.res.get() == b"/proc" {
                let r = &b.rest.b[to..b.rest.n];
                if has(r, b"/cwd/") || has(r, b"/root/") || has(r, b"/fd/") && r.iter().filter(|c| **c == b'/').count() > 3 {
                    self.lost(b"it read files through /proc");
                }
                self.seen.add(key);
                return;
            }
            let h = hash(b'd', &[b.res.get()]);
            if !last && self.dirs.has(h) {
                continue;
            }
            let mode = match lstat(b.res.c()) {
                Ok(m) => m & S_IFMT,
                Err(_) => {
                    self.note(b'm', b.res.get());
                    self.seen.add(key);
                    return;
                }
            };
            dir = mode == S_IFDIR;
            if dir {
                self.dirs.add(h);
                continue;
            }
            if mode == S_IFLNK && !(last && nofollow && !slash) {
                self.note(b'r', b.res.get());
                links += 1;
                let r = unsafe { sys(nr::READLINKAT, [AT_FDCWD as usize, b.res.c(), b.link.b.as_ptr() as usize, PATH, 0, 0]) };
                if r <= 0 || links > 40 {
                    self.seen.add(key);
                    return;
                }
                b.link.n = r as usize;
                b.link.over = false;
                let rest = &b.rest.b[to..b.rest.n];
                b.link.push(rest);
                if b.link.over {
                    return self.lost(b"a path longer than it can follow");
                }
                if b.link.b[0] == b'/' {
                    b.res.clear();
                } else {
                    while b.res.n > 0 && b.res.b[b.res.n - 1] != b'/' {
                        b.res.n -= 1;
                    }
                    b.res.n = b.res.n.saturating_sub(1);
                }
                core::mem::swap(&mut b.rest, &mut b.link);
                at = 0;
                continue;
            }
            if mode == S_IFLNK {
                // The link itself.
                self.note(b'r', b.res.get());
                self.seen.add(key);
                return;
            }
        }
        self.note(if what == What::Read && !dir { b'r' } else { b's' }, b.res.get());
        self.seen.add(key);
    }
}

fn has(s: &[u8], part: &[u8]) -> bool {
    s.windows(part.len()).any(|w| w == part)
}

/// A path's mode, not following it.
fn lstat(path: usize) -> Result<u16, isize> {
    // struct statx: 256 bytes, its mode at 28 on every architecture.
    let mut st = [0u64; 32];
    let r = unsafe { sys(nr::STATX, [AT_FDCWD as usize, path, 0x100, 1, st.as_mut_ptr() as usize, 0]) };
    if r < 0 { Err(r) } else { Ok(unsafe { (st.as_ptr() as *const u8).add(28).cast::<u16>().read() }) }
}

/// Copy from a watched process: what it couldn't read is an error.
fn copy(pid: u32, from: usize, to: &mut [u8]) -> isize {
    let (l, r) = ([to.as_mut_ptr() as usize, to.len()], [from, to.len()]);
    unsafe { sys(nr::PROCESS_VM_READV, [pid as usize, l.as_ptr() as usize, 1, r.as_ptr() as usize, 1, 0]) }
}

/// A NUL-terminated string of a watched process into `b`. `Err`: the kernel's refusal.
fn string(pid: u32, from: usize, b: &mut Buf) -> Result<(), isize> {
    b.clear();
    if from == 0 {
        return Err(EFAULT);
    }
    let mut at = from;
    while b.n < PATH {
        // To the page's end at most: the next one may not be there. Most paths are short.
        let want = (4096 - at % 4096).min(PATH - b.n).min(256);
        let n = b.n;
        let r = copy(pid, at, &mut b.b[n..n + want]);
        if r <= 0 {
            return Err(if r == 0 { EFAULT } else { r });
        }
        if let Some(z) = b.b[n..n + r as usize].iter().position(|c| *c == 0) {
            b.n = n + z;
            return Ok(());
        }
        b.n += r as usize;
        at += r as usize;
    }
    b.over = true;
    Ok(())
}

fn digits(mut n: u32, out: &mut [u8; 10]) -> &[u8] {
    let mut i = 10;
    loop {
        i -= 1;
        out[i] = b'0' + (n % 10) as u8;
        n /= 10;
        if n == 0 {
            return &out[i..];
        }
    }
}

/// The directory a relative path of `pid` starts at (`fd`, or its own), or the file `fd` is.
fn place(pid: u32, fd: i32, to: &mut Buf) -> bool {
    let mut p = Buf::new();
    let mut d = [0; 10];
    p.push(b"/proc/");
    p.push(digits(pid, &mut d));
    if fd == AT_FDCWD {
        p.push(b"/cwd");
    } else {
        p.push(b"/fd/");
        p.push(digits(fd as u32, &mut d));
    }
    let r = unsafe { sys(nr::READLINKAT, [AT_FDCWD as usize, p.c(), to.b.as_ptr() as usize, PATH, 0, 0]) };
    to.over = false;
    to.n = if r > 0 { r as usize } else { 0 };
    r > 0 && to.b[0] == b'/'
}

#[repr(C)]
struct Notif {
    id: u64,
    pid: u32,
    flags: u32,
    nr: i32,
    arch: u32,
    ip: u64,
    args: [u64; 6],
}

impl Watch {
    fn call(&mut self, n: &Notif, listener: i32) {
        if n.arch != nr::ARCH || n.nr < 0 || n.nr >= 0x4000_0000 {
            return self.lost(b"it ran a program of another architecture");
        }
        let a = &n.args;
        let (cwd, call) = (AT_FDCWD, n.nr as usize);
        let fd = |i: usize| a[i] as i32;
        match call {
            nr::OPENAT => self.path(n, listener, fd(0), a[1], if a[2] & O_PATH != 0 { What::Look } else { What::Read }, a[2] & (O_CREAT | 0o200) == O_CREAT | 0o200),
            OPENAT2 => {
                let mut flags = [0u8; 8];
                copy(n.pid, a[2] as usize, &mut flags);
                let f = u64::from_ne_bytes(flags);
                self.path(n, listener, fd(0), a[1], if f & O_PATH != 0 { What::Look } else { What::Read }, false)
            }
            nr::NEWFSTATAT => self.path(n, listener, fd(0), a[1], What::Look, a[3] & 0x100 != 0),
            nr::STATX => self.path(n, listener, fd(0), a[1], What::Look, a[2] & 0x100 != 0),
            nr::FACCESSAT => self.path(n, listener, fd(0), a[1], What::Look, false),
            FACCESSAT2 => self.path(n, listener, fd(0), a[1], What::Look, a[3] & 0x100 != 0),
            nr::READLINKAT => self.path(n, listener, fd(0), a[1], What::Look, true),
            nr::UNLINKAT => self.path(n, listener, fd(0), a[1], What::Look, true),
            nr::RENAMEAT | nr::RENAMEAT2 | nr::LINKAT => {
                self.path(n, listener, fd(0), a[1], What::Read, true);
                self.path(n, listener, fd(2), a[3], What::Look, true);
            }
            nr::TRUNCATE => self.path(n, listener, cwd, a[0], What::Read, false),
            nr::CHDIR => self.path(n, listener, cwd, a[0], What::Look, false),
            nr::EXECVE => self.exec(n, listener, cwd, a[0]),
            nr::EXECVEAT => self.exec(n, listener, fd(0), a[1]),
            nr::GETDENTS64 => self.listed(n),
            nr::CONNECT => self.address(n, a[1] as usize, a[2] as usize),
            nr::SENDTO => self.address(n, a[4] as usize, a[5] as usize),
            nr::SENDMSG | nr::SENDMMSG => {
                // struct msghdr starts with the address and its length.
                let mut m = [0u8; 16];
                if copy(n.pid, a[1] as usize, &mut m) == 16 {
                    let name = u64::from_ne_bytes([m[0], m[1], m[2], m[3], m[4], m[5], m[6], m[7]]);
                    let len = u32::from_ne_bytes([m[8], m[9], m[10], m[11]]);
                    self.address(n, name as usize, len as usize);
                }
            }
            _ => self.old(n, listener),
        }
    }

    #[cfg(target_arch = "x86_64")]
    fn old(&mut self, n: &Notif, listener: i32) {
        let (a, cwd) = (&n.args, AT_FDCWD);
        match n.nr as usize {
            nr::OPEN => self.path(n, listener, cwd, a[0], if a[1] & O_PATH != 0 { What::Look } else { What::Read }, a[1] & (O_CREAT | 0o200) == O_CREAT | 0o200),
            nr::CREAT => self.path(n, listener, cwd, a[0], What::Read, false),
            nr::STAT | nr::ACCESS => self.path(n, listener, cwd, a[0], What::Look, false),
            nr::LSTAT | nr::READLINK | nr::UNLINK => self.path(n, listener, cwd, a[0], What::Look, true),
            nr::RENAME | nr::LINK => {
                self.path(n, listener, cwd, a[0], What::Read, true);
                self.path(n, listener, cwd, a[1], What::Look, true);
            }
            nr::GETDENTS => self.listed(n),
            _ => {}
        }
    }
    #[cfg(target_arch = "aarch64")]
    fn old(&mut self, _: &Notif, _: i32) {}

    /// Whether a watched call is still waiting: one that isn't (its process was killed) says
    /// nothing, and its pid may be another's by now.
    fn waits(&self, n: &Notif, listener: i32) -> bool {
        unsafe { sys(nr::IOCTL, [listener as usize, 0x4008_2102, &n.id as *const u64 as usize, 0, 0, 0]) == 0 }
    }

    /// The path of a call into [`B`]: `false` when there's nothing to follow.
    fn named(&mut self, n: &Notif, listener: i32, fd: i32, path: u64) -> bool {
        let b = unsafe { &mut B };
        match string(n.pid, path as usize, &mut b.path) {
            Ok(()) => {}
            // The call fails the same way, or its process is gone.
            Err(EFAULT) => return false,
            Err(_) => {
                if self.waits(n, listener) {
                    self.lost(b"it ran a process that can't be watched");
                }
                return false;
            }
        }
        // About a file it has open already.
        if b.path.n == 0 {
            return false;
        }
        b.base.clear();
        if b.path.b[0] != b'/' && !place(n.pid, fd, &mut b.base) {
            if self.waits(n, listener) && fd == AT_FDCWD {
                self.lost(b"it ran a process that can't be watched");
            }
            return false;
        }
        true
    }

    fn path(&mut self, n: &Notif, listener: i32, fd: i32, path: u64, what: What, nofollow: bool) {
        if self.named(n, listener, fd, path) {
            self.follow(what, nofollow);
        }
    }

    /// A program: itself, and what a script of the workspace says runs it.
    fn exec(&mut self, n: &Notif, listener: i32, fd: i32, path: u64) {
        if !self.named(n, listener, fd, path) {
            return;
        }
        self.follow(What::Read, false);
        let b = unsafe { &mut B };
        if !b.res.get().starts_with(self.root) {
            return;
        }
        let f = unsafe { sys(nr::OPENAT, [AT_FDCWD as usize, b.res.c(), O_CLOEXEC, 0, 0, 0]) };
        if f < 0 {
            return;
        }
        let r = unsafe { sys(nr::READ, [f as usize, b.link.b.as_ptr() as usize, 256, 0, 0, 0]) };
        unsafe { sys(nr::CLOSE, [f as usize, 0, 0, 0, 0, 0]) };
        if r > 2 && &b.link.b[..2] == b"#!" {
            let line = &b.link.b[2..r as usize];
            let from = line.iter().position(|c| *c != b' ' && *c != b'\t').unwrap_or(0);
            let line = &line[from..];
            let to = line.iter().position(|c| matches!(c, b' ' | b'\t' | b'\n')).unwrap_or(line.len());
            b.path.clear();
            b.path.push(&line[..to]);
            if b.path.n > 0 && (b.path.b[0] == b'/' || place(n.pid, AT_FDCWD, &mut b.base)) {
                self.follow(What::Read, false);
            }
        }
    }

    fn listed(&mut self, n: &Notif) {
        let b = unsafe { &mut B };
        if place(n.pid, n.args[0] as i32, &mut b.base) {
            self.note(b'l', b.base.get());
        }
    }

    /// A network address: noted unless it's this container's own.
    fn address(&mut self, n: &Notif, at: usize, len: usize) {
        if self.setup || at == 0 || len < 4 {
            return;
        }
        let mut s = [0u8; 28];
        let want = len.min(28);
        if copy(n.pid, at, &mut s[..want]) < 4 {
            return;
        }
        let family = u16::from_ne_bytes([s[0], s[1]]);
        let v4 = |a: &[u8]| (a[0] == 127 && a != [127, 0, 0, 11]) || a == [0, 0, 0, 0];
        let (own, ip4) = match family {
            2 if want >= 8 => (v4(&s[4..8]), Some([s[4], s[5], s[6], s[7]])),
            10 if want >= 24 => {
                let ip = &s[8..24];
                let mapped = ip[..10].iter().all(|b| *b == 0) && ip[10] == 0xff && ip[11] == 0xff;
                let zeros = ip[..15].iter().all(|b| *b == 0) && ip[15] <= 1;
                (zeros || mapped && v4(&ip[12..16]), mapped.then(|| [ip[12], ip[13], ip[14], ip[15]]))
            }
            2 | 10 => (false, None),
            // Unix sockets and the kernel's own families stay in the container.
            _ => (true, None),
        };
        if own {
            return;
        }
        let mut t = Buf::new();
        let mut d = [0; 10];
        match ip4 {
            Some(ip) => {
                for (i, b) in ip.iter().enumerate() {
                    if i > 0 {
                        t.push(b".");
                    }
                    t.push(digits(*b as u32, &mut d));
                }
            }
            None => t.push(b"ipv6"),
        }
        t.push(b":");
        t.push(digits(u16::from_be_bytes([s[2], s[3]]) as u32, &mut d));
        self.say(b'n', t.get());
    }
}

/// The filter: watched calls to the listener, io_uring (which no filter sees into) refused as a
/// kernel without it does, everything else as it was.
fn filter(prog: &mut [u64; 96]) -> usize {
    const LD: u16 = 0x20;
    const JEQ: u16 = 0x15;
    const JGE: u16 = 0x35;
    const RET: u16 = 0x06;
    const ALLOW: u32 = 0x7fff_0000;
    const NOTIF: u32 = 0x7fc0_0000;
    const NOSYS: u32 = 0x0005_0000 | 38;
    let ins = |code: u16, jt: u8, jf: u8, k: u32| u64::from_le_bytes([code as u8, (code >> 8) as u8, jt, jf, k as u8, (k >> 8) as u8, (k >> 16) as u8, (k >> 24) as u8]);
    let mut n = 0;
    let mut put = |i: u64| {
        prog[n] = i;
        n += 1;
    };
    put(ins(LD, 0, 0, 4));
    put(ins(JEQ, 1, 0, nr::ARCH));
    put(ins(RET, 0, 0, NOTIF));
    put(ins(LD, 0, 0, 0));
    put(ins(JGE, 0, 1, 0x4000_0000));
    put(ins(RET, 0, 0, NOTIF));
    put(ins(JEQ, 0, 1, IO_URING_SETUP as u32));
    put(ins(RET, 0, 0, NOSYS));
    // `sendto` only with an address (its fifth argument).
    put(ins(JEQ, 0, 6, nr::SENDTO as u32));
    put(ins(LD, 0, 0, 16 + 4 * 8));
    put(ins(JEQ, 0, 2, 0));
    put(ins(LD, 0, 0, 16 + 4 * 8 + 4));
    put(ins(JEQ, 1, 0, 0));
    put(ins(RET, 0, 0, NOTIF));
    put(ins(RET, 0, 0, ALLOW));
    for c in WATCHED.iter().chain(nr::OLD.iter()).filter(|c| **c != nr::SENDTO) {
        put(ins(JEQ, 0, 1, *c as u32));
        put(ins(RET, 0, 0, NOTIF));
    }
    put(ins(RET, 0, 0, ALLOW));
    n
}

/// What [`job`] says in place of a listener when it chose not to watch.
const WOULD_CHANGE: i32 = -10_000;

/// In the new process: watch itself, tell the watcher, and become the shell. Only returns by
/// exiting.
fn job(tell: i32, script: *const u8, envp: *const *const u8) -> ! {
    let mut prog = [0u64; 96];
    let len = filter(&mut prog);
    let fprog: [usize; 2] = [len, prog.as_ptr() as usize];
    // A filter needs `no_new_privs`, under which `sudo` no longer works. Whoever isn't root and
    // still could use it keeps it, unwatched.
    let mut fd = WOULD_CHANGE as isize;
    if unsafe { sys(nr::GETEUID, [0; 6]) } == 0 || unsafe { sys(nr::PRCTL, [39, 0, 0, 0, 0, 0]) } == 1 {
        unsafe { sys(nr::PRCTL, [38, 1, 0, 0, 0, 0]) };
        // A signal can't interrupt a call the watcher has (from Linux 5.19); else without.
        fd = unsafe { sys(nr::SECCOMP, [1, 8 | 32, fprog.as_ptr() as usize, 0, 0, 0]) };
        if fd == -22 {
            fd = unsafe { sys(nr::SECCOMP, [1, 8, fprog.as_ptr() as usize, 0, 0, 0]) };
        }
    }
    write_all(tell, &(fd as i32).to_ne_bytes());
    let argv: [*const u8; 4] = [c"sh".as_ptr().cast(), c"-c".as_ptr().cast(), script, core::ptr::null()];
    // `sh` as the image's PATH finds it.
    let mut path: &[u8] = b"/usr/local/sbin:/usr/local/bin:/usr/sbin:/usr/bin:/sbin:/bin";
    let mut e = envp;
    while !unsafe { e.read() }.is_null() {
        let v = cstr(unsafe { e.read() });
        if let Some(p) = v.strip_prefix(b"PATH=") {
            path = p;
        }
        e = unsafe { e.add(1) };
    }
    let mut last = ENOENT;
    for dir in path.split(|c| *c == b':') {
        let mut p = Buf::new();
        p.push(if dir.is_empty() { b"." } else { dir });
        p.push(b"/sh");
        if p.over {
            continue;
        }
        let r = unsafe { sys(nr::EXECVE, [p.c(), argv.as_ptr() as usize, envp as usize, 0, 0, 0]) };
        if r != ENOENT {
            last = r;
        }
    }
    write_all(tell, &(last as i32).to_ne_bytes());
    exit(127)
}

/// How often the watcher looks for the next call before it sleeps (docs/code/proofs.md,
/// "What watching costs").
const SPIN: usize = 200;

fn cstr(p: *const u8) -> &'static [u8] {
    unsafe { core::slice::from_raw_parts(p, strlen(p)) }
}

/// Run one script watched, to its end: its exit code as a shell says it.
fn watch(w: &mut Watch, script: *const u8, envp: *const *const u8) -> i32 {
    let mut pipe = [0i32; 2];
    if unsafe { sys(nr::PIPE2, [pipe.as_mut_ptr() as usize, O_CLOEXEC, 0, 0, 0, 0]) } < 0 {
        return 125;
    }
    // Sharing its open files until it becomes the shell: the listener it opens is this
    // process's too.
    let pid = unsafe { sys(nr::CLONE, [0x400 | 17, 0, 0, 0, 0, 0]) };
    if pid == 0 {
        job(pipe[1], script, envp);
    }
    if pid < 0 {
        return 125;
    }
    let mut said = [0u8; 4];
    unsafe { sys(nr::READ, [pipe[0] as usize, said.as_mut_ptr() as usize, 4, 0, 0, 0]) };
    let listener = i32::from_ne_bytes(said);
    if listener == WOULD_CHANGE {
        w.lost(b"its image doesn't run as root, and following it would stop sudo from working");
    } else if listener < 0 {
        w.lost(b"this node's kernel can't watch a run's files");
    } else {
        let ended = unsafe { sys(PIDFD_OPEN, [pid as usize, 0, 0, 0, 0, 0]) };
        loop {
            // struct pollfd: fd, then what's asked and what's so. Calls come in bursts, and
            // being woken for each costs more than all the rest: look again for some tens of
            // microseconds before sleeping.
            let mut fds: [[i32; 2]; 2] = [[listener, 1], [ended as i32, 1]];
            let now = [0u64; 2];
            let mut r = 0;
            for _ in 0..SPIN {
                r = unsafe { sys(nr::PPOLL, [fds.as_mut_ptr() as usize, 2, now.as_ptr() as usize, 0, 0, 0]) };
                if r != 0 {
                    break;
                }
            }
            if r == 0 {
                r = unsafe { sys(nr::PPOLL, [fds.as_mut_ptr() as usize, 2, 0, 0, 0, 0]) };
            }
            if r == -4 {
                continue;
            }
            if r < 0 {
                break;
            }
            let (calls, done) = ((fds[0][1] >> 16) & 0xffff, (fds[1][1] >> 16) & 0xffff);
            if calls & 1 != 0 {
                let mut n = Notif { id: 0, pid: 0, flags: 0, nr: 0, arch: 0, ip: 0, args: [0; 6] };
                if unsafe { sys(nr::IOCTL, [listener as usize, 0xC050_2100, &mut n as *mut Notif as usize, 0, 0, 0]) } == 0 {
                    w.call(&n, listener);
                    // Let it go on, as if nothing watched. A process killed meanwhile needs no
                    // answer.
                    let answer: [u64; 3] = [n.id, 0, 1 << 32];
                    unsafe { sys(nr::IOCTL, [listener as usize, 0xC018_2101, answer.as_ptr() as usize, 0, 0, 0]) };
                }
                continue;
            }
            // What the shell left running ends with the container.
            if done != 0 || calls != 0 {
                break;
            }
        }
        unsafe { sys(nr::CLOSE, [ended as usize, 0, 0, 0, 0, 0]) };
    }
    let mut status = 0i32;
    loop {
        let r = unsafe { sys(nr::WAIT4, [pid as usize, &mut status as *mut i32 as usize, 0, 0, 0, 0]) };
        if r != -4 {
            break;
        }
    }
    // Written only when no `sh` could start.
    unsafe { sys(nr::CLOSE, [pipe[1] as usize, 0, 0, 0, 0, 0]) };
    if unsafe { sys(nr::READ, [pipe[0] as usize, said.as_mut_ptr() as usize, 4, 0, 0, 0]) } == 4 {
        let mut d = [0; 10];
        w.say(b'e', digits((-i32::from_ne_bytes(said)) as u32, &mut d));
    }
    unsafe { sys(nr::CLOSE, [pipe[0] as usize, 0, 0, 0, 0, 0]) };
    if status & 0x7f == 0 { (status >> 8) & 0xff } else { 128 + (status & 0x7f) }
}

extern "C" fn start(sp: *const usize) -> ! {
    let argc = unsafe { sp.read() };
    let argv = unsafe { sp.add(1) } as *const *const u8;
    let envp = unsafe { sp.add(argc + 2) } as *const *const u8;
    if argc != 5 {
        write_all(2, b"roll-watch <report> <root> <setup> <run>\n");
        exit(125);
    }
    let arg = |i: usize| unsafe { argv.add(i).read() };
    let mut w = Watch { root: cstr(arg(2)), out: map(OUT), len: 0, seen: Set::new(19), said: Set::new(19), dirs: Set::new(16), setup: true };
    let head = b"roll-watch 1\n";
    unsafe { core::ptr::copy_nonoverlapping(head.as_ptr(), w.out, head.len()) };
    w.len = head.len();
    let mut code = 0;
    if !cstr(arg(3)).is_empty() {
        code = watch(&mut w, arg(3), envp);
    }
    if code == 0 {
        w.setup = false;
        code = watch(&mut w, arg(4), envp);
    }
    unsafe { w.out.add(w.len).write(b'.') };
    w.len += 1;
    let f = unsafe { sys(nr::OPENAT, [AT_FDCWD as usize, arg(1) as usize, O_CLOEXEC | 0o1101, 0o644, 0, 0]) };
    if f >= 0 {
        write_all(f as i32, unsafe { core::slice::from_raw_parts(w.out, w.len) });
    }
    exit(code)
}
