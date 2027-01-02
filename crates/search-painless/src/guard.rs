//! Guards that keep one script from taking the whole node down.
//!
//! Elasticsearch runs scripts on a JVM that turns runaway scripts into exceptions: a deep
//! recursion is a `StackOverflowError`, a huge array an `OutOfMemoryError`, both converted to a
//! `script_exception`. A Rust process aborts on both instead, so everything a script can make
//! arbitrarily deep or large goes through this module:
//!
//! - **Native stack.** Executions and compilations open a [`StackScope`] that fixes the lowest
//!   stack address recursive code may reach. Recursive algorithms over script data (`toString`,
//!   `hashCode`, `equals`, comparisons, JSON conversion) and the compiler's tree walks test
//!   [`stack_exhausted`] at each level. Code that cannot return an error records the overflow
//!   with [`note_overflow`] and returns a placeholder; the interpreter turns the record into a
//!   `stack_overflow_error` after the library call (see [`take_pending`]).
//! - **Dropping.** Values nest without bound (`l = [l]` a million times), and dropping a nested
//!   value recursively would overflow the stack. The containers hand their contents to
//!   [`drop_nested`], which drops recursively up to a fixed depth and queues deeper levels on a
//!   thread-local work list drained by the outermost drop: constant stack, no allocation unless
//!   the nesting is actually deep.
//! - **Object size.** A script-controlled size (`new int[n]`, a doubling string, `addAll` of a
//!   list onto itself) is checked with [`check_bytes`] against a per-object cap before memory is
//!   allocated, and fails like the JVM: an uncatchable `OutOfMemoryError`.
//! - **Memory per execution.** One object under the cap proves nothing about the total: a
//!   128 MiB string added to a list a thousand times is 125 GiB. Each execution opens a
//!   [`MemoryScope`], an account of the bytes it holds against the operator's limit
//!   ([`crate::Settings::max_execution_bytes`]). The host's global allocator is wrapped in
//!   [`Counting`], which subtracts every allocation on the thread from the account's room and
//!   adds every free back: one add per call, no atomics, so values that die give their bytes
//!   back and the account is what the execution holds, not what it ever allocated. Sizes a
//!   script controls are checked against the room before they are allocated ([`check_bytes`]);
//!   small allocations are caught when the interpreter next leaves its arithmetic loop
//!   ([`memory_exhausted`]). Host calls come in three kinds: those whose allocations the
//!   script can't keep (doc-values buffers, caches) run outside the account ([`paused`]); a
//!   document's `_source` is charged but left out of the limit ([`hosted`]); and those whose
//!   results become the script's or whose errors it may hold (stored fields, term statistics,
//!   the shard's name, the rank functions' cancellation poll) simply run charged, so what they
//!   make and what is freed of it match. [`crate::Host::script_memory`] is asked with the
//!   account open during an execution and after it closes at its end, and never by an execution
//!   another's host call started (that one is charged it and its host reports). Frees of data
//!   the execution didn't make can offset its own allocations but never take its balance below
//!   zero, so they never let it grow the thread by more than the limit. Past the limit the
//!   script fails like Elasticsearch 9.5's own
//!   per-execution guard (`script.painless.max_allocation_bytes`): an uncatchable
//!   `painless_error`.

use std::cell::{Cell, RefCell};
use std::sync::atomic::{AtomicU64, Ordering};

/// The global allocator that keeps the running execution's account (see the module docs), and the number it keeps it in:
/// bytes the execution may still allocate before its account is looked at. Hosts that run scripts wrap their allocator in
/// it; without it executions are only bounded per object.
pub use thread_heap::Counting;
use thread_heap::{IDLE_ROOM, ROOM};

use crate::types::cls;
use crate::value::{JIndexMap, Value};
use crate::vm::{Throw, Thrown};

/// Native stack one execution may use below its entry frame. Hosts run scripts on threads
/// with at least 2 MiB of stack (Rust's default), which leaves room for the host's own frames.
pub const EXECUTION_STACK: usize = 1024 * 1024;

/// Stack of the thread a compilation runs on, and how much of it parsing and analysis may use.
/// They recurse once per nesting level of the source and refuse deeper sources; the later
/// passes (code generation, the fast-path planner, dropping the trees) walk the same depth with
/// the rest of the stack. Elasticsearch fails somewhere between 300 and 1,000 levels of
/// parentheses; this allows several thousand.
pub const COMPILE_THREAD_STACK: usize = 256 * 1024 * 1024;
pub const COMPILE_STACK: usize = 64 * 1024 * 1024;

/// Default for [`crate::Settings::max_object_bytes`].
pub const DEFAULT_MAX_OBJECT_BYTES: usize = 256 * 1024 * 1024;

thread_local! {
    /// Lowest stack address recursive code may reach; 0 outside executions and compilations.
    static STACK_LIMIT: Cell<usize> = const { Cell::new(0) };
    /// A failure recorded by code that could not return an error.
    static PENDING: Cell<Pending> = const { Cell::new(Pending::None) };
    /// Largest single object (array, string, collection) a script may build, in bytes.
    static MAX_OBJECT: Cell<usize> = const { Cell::new(DEFAULT_MAX_OBJECT_BYTES) };
    /// Recursion depth of [`drop_nested`].
    static DROP_DEPTH: Cell<u32> = const { Cell::new(0) };
    static DEFERRED: RefCell<Vec<Deferred>> = const { RefCell::new(Vec::new()) };
    static PENDING_THROWN: RefCell<Option<Thrown>> = const { RefCell::new(None) };
}

/// Where Java detects a `BigInteger` range overflow (picks the JDK frames of the exception).
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum BigSite {
    /// `checkRange` in a constructor.
    Range,
    /// `checkRange` of `shiftLeft`'s result.
    ShiftLeft,
    /// `checkRange` of `shiftRight(Integer.MIN_VALUE)`'s result.
    ShiftRight,
    /// `pow`: the power of two does not shift by an `int`.
    PowShift,
    /// `pow`: the size estimate.
    Pow,
    /// `pow` of ±2^k: its final `shiftLeft`.
    PowShiftLeft,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Pending {
    None,
    Overflow,
    OutOfMemory,
    /// `BigInteger would overflow supported range`, from arithmetic that returns plain values.
    BigOverflow(BigSite),
    /// Any other exception, held in `PENDING_THROWN`.
    Thrown,
}

/// The current stack address (approximately: the address of a local).
#[inline(always)]
pub fn sp() -> usize {
    let marker = 0u8;
    std::hint::black_box(&marker) as *const u8 as usize
}

/// Bounds the native stack of the code running while it is alive (an execution, a
/// compilation). Nested scopes only ever tighten the limit.
pub struct StackScope {
    prev: usize,
    prev_max: usize,
}

impl StackScope {
    pub fn enter(budget: usize, max_object: usize) -> StackScope {
        let prev = STACK_LIMIT.get();
        let limit = sp().saturating_sub(budget).max(1);
        if prev == 0 || limit > prev {
            STACK_LIMIT.set(limit);
        }
        let prev_max = MAX_OBJECT.replace(max_object);
        StackScope { prev, prev_max }
    }
}

/// Bounds the stack of a public entry point (`Value::to_java_string` called by a host) when
/// no execution has: recursive code then stops [`EXECUTION_STACK`] below it.
pub struct OuterScope {
    _inner: Option<StackScope>,
}

impl OuterScope {
    #[inline]
    pub fn enter() -> OuterScope {
        if STACK_LIMIT.get() != 0 {
            return OuterScope { _inner: None };
        }
        OuterScope { _inner: Some(StackScope::enter(EXECUTION_STACK, MAX_OBJECT.get())) }
    }
}

impl Drop for StackScope {
    fn drop(&mut self) {
        STACK_LIMIT.set(self.prev);
        MAX_OBJECT.set(self.prev_max);
    }
}

/// Whether the current frame is below the limit of the enclosing [`StackScope`].
#[inline(always)]
pub fn stack_exhausted() -> bool {
    let limit = STACK_LIMIT.get();
    limit != 0 && sp() < limit
}

/// Records a stack overflow inside code that cannot return an error.
#[cold]
pub fn note_overflow() {
    if PENDING.get() == Pending::None {
        PENDING.set(Pending::Overflow);
    }
}

/// Records an object grown past [`max_object_bytes`] inside code that cannot return an error
/// (`toString` of a value whose text would be larger, …).
#[cold]
pub fn note_out_of_memory() {
    if PENDING.get() == Pending::None {
        PENDING.set(Pending::OutOfMemory);
    }
}

/// Records a `BigInteger` result outside Java's supported range (2^31 - 1 bits) inside
/// arithmetic that cannot return an error; it surfaces as Java's `ArithmeticException` after the
/// library call.
#[cold]
pub fn note_big_overflow(site: BigSite) {
    if PENDING.get() == Pending::None {
        PENDING.set(Pending::BigOverflow(site));
    }
}

/// Takes a recorded `BigInteger` overflow (only that kind of pending failure).
pub fn take_big_overflow() -> Option<BigSite> {
    match PENDING.get() {
        Pending::BigOverflow(site) => {
            PENDING.set(Pending::None);
            Some(site)
        }
        _ => None,
    }
}

/// Records an exception raised inside code that cannot return one (a `toString` building text
/// the JDK would fail to build); it surfaces after the library call.
#[cold]
pub fn note_thrown(t: Thrown) {
    if PENDING.get() == Pending::None {
        PENDING.set(Pending::Thrown);
        PENDING_THROWN.with(|p| *p.borrow_mut() = Some(t));
    }
}

/// For recursions over script data that cannot return an error: whether to stop here, as the
/// stack or the time is used up (recorded; it surfaces after the library call, an overflow as a
/// `stack_overflow_error`).
#[inline(always)]
pub fn too_deep() -> bool {
    if stack_exhausted() {
        note_overflow();
        return true;
    }
    // (a list that holds another twice, which holds another twice, … is soon longer than any time)
    !go_on(1)
}

/// For text built by code that cannot return an error: whether `len` bytes is too much (the
/// failure is recorded and surfaces as an `out_of_memory_error` after the library call).
#[inline(always)]
pub fn too_long(len: usize) -> bool {
    if len > MAX_OBJECT.get() {
        note_out_of_memory();
        return true;
    }
    over_budget()
}

/// For code that cannot return an error: whether the running execution is past its memory
/// limit (the failure is recorded and surfaces after the library call, see [`take_pending`]).
#[inline(always)]
pub fn over_budget() -> bool {
    if memory_exhausted()
        && let Err(t) = refill(0)
    {
        note_thrown(t);
        return true;
    }
    false
}

/// For code that cannot return an error, before it allocates `bytes` it knows of: whether they
/// fit (if not, the failure is recorded and surfaces after the library call).
pub fn reserve_or_note(bytes: u64) -> bool {
    match check_bytes(bytes) {
        Ok(()) => true,
        Err(t) => {
            note_thrown(t);
            false
        }
    }
}

/// Looks at the running execution's account, and at its time, from inside a library loop (a
/// split's pieces, a parsed document's nodes, a stream's elements): past a limit the call fails
/// there, not after it has made them all. Two thread-local loads and compares.
#[inline(always)]
pub fn poll() -> Result<(), Thrown> {
    if memory_exhausted() {
        refill(0)?;
    }
    work(1)
}

/// `n` units of the running execution's work are done (one: a call, an element, about 32 limbs
/// of a big number): fails once its time has passed ([`thread_time`]), which no `catch` holds up.
#[inline(always)]
pub fn work(n: u32) -> Result<(), Thrown> {
    thread_time::spend(n).map_err(timed_out)
}

/// [`work`] for code that cannot return an error: whether to go on. (The failure is recorded
/// and surfaces after the library call, see [`take_pending`].)
#[inline(always)]
pub fn go_on(n: u32) -> bool {
    match thread_time::spend(n) {
        Ok(()) => true,
        Err(o) => {
            note_thrown(timed_out(o));
            false
        }
    }
}

/// The error of an execution whose time has passed, or that nobody waits for any more: what a
/// host's [`crate::Host::check_cancelled`] fails with.
#[cold]
pub fn timed_out(o: thread_time::Over) -> Thrown {
    let (kind, reason) = match o {
        thread_time::Over::Late => ("time_exceeded_exception", "time exceeded"),
        thread_time::Over::Gone => ("task_cancelled_exception", "task cancelled [by user request]"),
    };
    crate::vm::cancelled_error(crate::host::HostError { kind, reason: reason.into(), frames: Vec::new(), fields: Vec::new() })
}

/// Strings built by library code as values, looking at the account as they are made.
pub fn string_values(items: Vec<String>) -> Result<Vec<Value>, Thrown> {
    check_new_elements(items.len())?;
    let mut out = Vec::with_capacity(items.len());
    for s in items {
        poll()?;
        out.push(Value::string(s));
    }
    Ok(out)
}

/// Clears the recorded failure and returns it as the error to throw.
#[inline(always)]
pub fn take_pending() -> Option<Thrown> {
    match PENDING.get() {
        Pending::None => None,
        p => {
            PENDING.set(Pending::None);
            Some(match p {
                Pending::OutOfMemory => out_of_memory("Java heap space"),
                Pending::BigOverflow(site) => crate::bignum::overflow_error(site, &[]),
                Pending::Thrown => PENDING_THROWN.with(|p| p.borrow_mut().take()).unwrap_or_else(|| out_of_memory("Java heap space")),
                _ => stack_overflow(),
            })
        }
    }
}

/// The compile error of a source nested too deeply for the compiler's stack (Elasticsearch:
/// a `StackOverflowError` while parsing, reported without a location).
pub fn compile_overflow() -> crate::error::CompileError {
    crate::error::CompileError::unlocated("stack_overflow_error", "")
}

/// [`compile_overflow`] when the compiler is out of stack.
#[inline(always)]
pub fn compile_stack() -> Result<(), crate::error::CompileError> {
    if stack_exhausted() {
        return Err(compile_overflow());
    }
    Ok(())
}

/// `java.lang.StackOverflowError` (uncatchable, reported as `stack_overflow_error`).
pub fn stack_overflow() -> Thrown {
    let mut t = Throw::new(cls::THROWABLE, None);
    t.catchable = false;
    t.es_type = Some("stack_overflow_error");
    t
}

/// `java.lang.OutOfMemoryError` with the JVM's message (uncatchable, reported as
/// `out_of_memory_error`).
pub fn out_of_memory(message: &str) -> Thrown {
    let mut t = Throw::new(cls::THROWABLE, Some(message.to_string()));
    t.catchable = false;
    t.es_type = Some("out_of_memory_error");
    t
}

/// The JVM refuses arrays longer than this outright.
pub const MAX_ARRAY_LENGTH: u64 = i32::MAX as u64 - 2;

/// Checks that an object of `bytes` bytes may be created: under the per-object cap, and within
/// what the running execution may still hold.
#[inline]
pub fn check_bytes(bytes: u64) -> Result<(), Thrown> {
    if bytes > MAX_OBJECT.get() as u64 {
        return Err(out_of_memory("Java heap space"));
    }
    let room = ROOM.get();
    if bytes as i64 > room || room > CAP.get() {
        return refill(bytes as i64);
    }
    Ok(())
}

// ----------------------------------------------------------------------------------- memory

/// Default for [`crate::Settings::max_execution_bytes`] until the host sets its own
/// ([`set_default_max_execution_bytes`]).
pub const DEFAULT_EXECUTION_BYTES: u64 = 64 << 20;

static DEFAULT_EXECUTION: AtomicU64 = AtomicU64::new(DEFAULT_EXECUTION_BYTES);

/// Sets the per-execution memory limit engines created afterwards default to (the node's
/// setting; 0: no limit).
///
/// # Panics
///
/// When a limit is set but the process's global allocator isn't wrapped in [`Counting`]: the
/// limit would silently bound nothing.
pub fn set_default_max_execution_bytes(bytes: u64) {
    assert!(bytes == 0 || counting_installed(), "a Painless memory limit needs the global allocator wrapped in search_painless::Counting");
    DEFAULT_EXECUTION.store(bytes, Ordering::Relaxed);
}

/// Whether the global allocator keeps executions' accounts ([`Counting`]): an allocation inside
/// a scope moves it.
pub fn counting_installed() -> bool {
    let _scope = MemoryScope::enter(0);
    let before = MemoryScope::held();
    let probe = std::hint::black_box(Box::new([0u8; 64]));
    let moved = MemoryScope::held() != before;
    drop(probe);
    moved
}

pub fn default_max_execution_bytes() -> u64 {
    DEFAULT_EXECUTION.load(Ordering::Relaxed)
}

/// How much an execution may grow between two looks at its account (and reports to its host).
const STEP: i64 = 1 << 20;

/// What this thread holds of what it allocated since `ROOM` was last set, negated: tests measure
/// what a structure built on the thread holds by the difference.
#[cfg(test)]
pub(crate) fn room() -> i64 {
    ROOM.get()
}

thread_local! {
    /// The room last handed out: frees can push [`ROOM`] above it only by giving back what was
    /// allocated before, possibly data the execution didn't make, so the account is looked at
    /// then too (one unsigned compare covers both, see [`memory_exhausted`]).
    static CAP: Cell<i64> = const { Cell::new(i64::MAX) };
    static ACCOUNT: Cell<Account> = const { Cell::new(Account::IDLE) };
    /// What closed scopes on this thread passed on to the execution enclosing them (what that
    /// one is charged for them, see [`MemoryScope::close`]), summed: a host call that ran a
    /// script (a runtime field's) passes it on through [`paused`].
    static NESTED: Cell<i64> = const { Cell::new(0) };
    /// Host calls running ([`paused`], [`hosted`]): the account isn't looked at inside them
    /// (an execution they start opens its own).
    static HOSTING: Cell<u32> = const { Cell::new(0) };
}

#[derive(Clone, Copy)]
struct Account {
    /// An execution is running.
    active: bool,
    /// Bytes the execution may hold (`i64::MAX`: no limit).
    limit: i64,
    /// Room handed to [`ROOM`] since the execution began, plus what was forgiven: the execution
    /// holds `granted - ROOM` against its limit.
    granted: i64,
    /// Frees of data the execution didn't make: they give it no room (`granted` was raised by
    /// them), but they are real, so the host hears them (`granted - ROOM - forgiven`).
    forgiven: i64,
    /// Data the host handed the script that is charged but left out of the limit ([`hosted`]).
    exempt: i64,
    /// Another execution's account was open when this one opened: this one runs inside a host
    /// call of it (a runtime field's script read by a script), which is charged what this one
    /// keeps and whose host reports it, so this one reports nothing to its own host.
    enclosed: bool,
    /// What it held when the account was last looked at.
    checked: i64,
    /// What it held when it was last reported to the host.
    reported: i64,
}

impl Account {
    const IDLE: Account = Account { active: false, limit: i64::MAX, granted: IDLE_ROOM, forgiven: 0, exempt: 0, enclosed: false, checked: 0, reported: 0 };

    /// What the execution really holds: its allocations minus all its frees.
    fn net(&self, room: i64) -> i64 {
        self.granted.wrapping_sub(room).wrapping_sub(self.forgiven)
    }
}

/// The account of one execution, open while it is alive. Scopes nest: what an inner execution
/// keeps counts against the outer one.
pub struct MemoryScope {
    /// What the enclosing execution is charged for this one (default: what it holds now).
    pass_on: Option<i64>,
    prev_room: i64,
    prev_cap: i64,
    prev_hosting: u32,
    prev: Account,
    /// The account is this thread's: a scope can't move to another.
    _thread: std::marker::PhantomData<*const ()>,
}

impl MemoryScope {
    /// Opens an account of `limit` bytes (0: unlimited, still counted for the host).
    pub fn enter(limit: u64) -> MemoryScope {
        let limit = if limit == 0 { i64::MAX } else { limit.min(i64::MAX as u64) as i64 };
        let room = limit.min(STEP);
        thread_heap::kept(true);
        let prev_room = ROOM.replace(room);
        let prev_cap = CAP.replace(room);
        let prev_hosting = HOSTING.replace(0);
        let enclosed = ACCOUNT.get().active;
        let prev = ACCOUNT.replace(Account { active: true, limit, granted: room, forgiven: 0, exempt: 0, enclosed, checked: 0, reported: 0 });
        MemoryScope { pass_on: None, prev_room, prev_cap, prev_hosting, prev, _thread: std::marker::PhantomData }
    }

    /// Bytes the execution really holds now (allocations minus frees since it began).
    pub fn held() -> i64 {
        ACCOUNT.get().net(ROOM.get())
    }

    /// Whether another execution's account was open when this one opened (see `Account::enclosed`).
    /// An execution started without one (by the interpreter's fast path, a Lucene expression
    /// or the host itself) reports to its own host.
    pub fn enclosed() -> bool {
        ACCOUNT.get().enclosed
    }

    /// What the execution was handed by its host and left out of its limit ([`hosted`]).
    pub fn exempt() -> i64 {
        ACCOUNT.get().exempt
    }

    /// Closes the account, charging the enclosing execution (one a host call of it started
    /// this one in) `pass_on` bytes instead of what this one holds.
    pub fn close(mut self, pass_on: i64) {
        self.pass_on = Some(pass_on);
    }

    /// What the execution holds that the host has not been told about yet, marked as told.
    /// Always nothing for an enclosed execution ([`MemoryScope::enclosed`]): its caller's host
    /// reports it.
    pub fn unreported() -> i64 {
        let mut a = ACCOUNT.get();
        if a.enclosed {
            return 0;
        }
        let held = a.net(ROOM.get());
        let delta = held.wrapping_sub(a.reported);
        a.reported = held;
        ACCOUNT.set(a);
        delta
    }
}

impl Drop for MemoryScope {
    fn drop(&mut self) {
        let held = self.pass_on.unwrap_or_else(MemoryScope::held);
        ACCOUNT.set(self.prev);
        CAP.set(self.prev_cap);
        HOSTING.set(self.prev_hosting);
        ROOM.set(self.prev_room.wrapping_sub(held));
        thread_heap::kept(self.prev.active);
        NESTED.set(NESTED.get().wrapping_add(held));
    }
}

/// Runs code outside the running execution's account: what it allocates or frees (a host's
/// doc-values buffers and caches, a segment's fielddata) is not the script's. Nothing built
/// inside may reach the script or be freed inside an execution, since it was never charged: the
/// result is `Copy`, a host's error goes through [`crate::host::call`], anything else through
/// [`crate::vm::recharged`]. What a script started inside (a runtime field's) passes on when it
/// ends still counts.
#[inline(always)]
pub fn paused<R: Copy>(f: impl FnOnce() -> R) -> R {
    outside(f)
}

/// [`paused`] for a value made outside the account on purpose, to leave the execution: an error
/// an execution hands its host, so an execution a host call started leaves its caller nothing.
#[inline(always)]
pub fn outside<R>(f: impl FnOnce() -> R) -> R {
    struct Restore(i64, i64);
    impl Drop for Restore {
        #[inline(always)]
        fn drop(&mut self) {
            ROOM.set(self.0.wrapping_sub(NESTED.get().wrapping_sub(self.1)));
            HOSTING.set(HOSTING.get() - 1);
        }
    }
    HOSTING.set(HOSTING.get() + 1);
    let _restore = Restore(ROOM.get(), NESTED.get());
    f()
}

/// Runs a call into the host whose result the script may keep (a document's `_source`): what it
/// allocates is charged, so frees of it give back what was charged, and the host hears it as
/// the script's, but the running execution's limit leaves it out. Callers make sure the result
/// is made once per document, or the exemption would grow with every call.
pub fn hosted<R>(f: impl FnOnce() -> R) -> R {
    struct Hosting;
    impl Drop for Hosting {
        fn drop(&mut self) {
            HOSTING.set(HOSTING.get() - 1);
        }
    }
    let before = MemoryScope::held();
    HOSTING.set(HOSTING.get() + 1);
    let hosting = Hosting;
    let r = f();
    drop(hosting);
    let grew = MemoryScope::held().wrapping_sub(before);
    let mut a = ACCOUNT.get();
    if a.active && grew > 0 {
        a.exempt = a.exempt.saturating_add(grew);
        ACCOUNT.set(a);
    }
    r
}

/// Whether the running execution's account needs a look: its room is used up, or frees gave
/// back more than the room last handed out. The interpreter then calls [`refill`].
#[inline(always)]
pub fn memory_exhausted() -> bool {
    (ROOM.get() as u64) > CAP.get() as u64
}

/// Looks at the account before `need` more bytes are allocated (0: after allocations): fails
/// past the limit, and otherwise hands the execution more room.
#[cold]
#[inline(never)]
pub fn refill(need: i64) -> Result<(), Thrown> {
    let mut a = ACCOUNT.get();
    if !a.active {
        ROOM.set(IDLE_ROOM);
        return Ok(());
    }
    // inside a host call the account isn't the script's to look at (the call restores the room)
    if HOSTING.get() > 0 {
        return Ok(());
    }
    let room = ROOM.get();
    let mut held = a.granted.wrapping_sub(room);
    // frees beyond what the execution allocated returned data it didn't make (`params`, the
    // previous execution's leftovers): real for the host, no room for this execution
    if held < 0 {
        a.forgiven = a.forgiven.wrapping_sub(held);
        a.granted = room;
        held = 0;
    }
    let held = held.saturating_sub(a.exempt).max(0);
    let total = held.saturating_add(need);
    if total > a.limit {
        let bytes = if need > 0 { need } else { held.wrapping_sub(a.checked) };
        let mut t = crate::vm::painless_error(format!(
            "script allocation limit exceeded: allocation of [{bytes}] bytes brings the running total to [{total}] bytes, over the limit of [{}] bytes",
            a.limit
        ));
        // reported without a script portion, as Elasticsearch reports its own guard
        t.offset = Some(u32::MAX);
        return Err(t);
    }
    let new_room = a.limit.saturating_sub(held).min(need.saturating_add(STEP));
    a.granted = a.granted.wrapping_add(new_room.wrapping_sub(room));
    a.checked = held;
    ACCOUNT.set(a);
    ROOM.set(new_room);
    CAP.set(new_room);
    Ok(())
}

/// Checks that an object may grow to `bytes` bytes: under the per-object cap. What it has grown
/// by is in the execution's account already, which is looked at if it ran out.
#[inline]
fn check_growth(bytes: u64) -> Result<(), Thrown> {
    if bytes > MAX_OBJECT.get() as u64 {
        return Err(out_of_memory("Java heap space"));
    }
    if memory_exhausted() {
        return refill(0);
    }
    Ok(())
}

/// Checks a new array of `len` elements of `elem_bytes` each (Java's array header included).
pub fn check_array(len: u64, elem_bytes: u64) -> Result<(), Thrown> {
    if len > MAX_ARRAY_LENGTH {
        return Err(out_of_memory("Requested array size exceeds VM limit"));
    }
    check_bytes(16u64.saturating_add(len.saturating_mul(elem_bytes)))
}

/// Checks a new string of `len` UTF-16 units, before it is built: under the object cap and
/// within what the running execution may still hold.
#[inline]
pub fn check_new_string(len: usize) -> Result<(), Thrown> {
    if len as u64 > MAX_ARRAY_LENGTH {
        return Err(out_of_memory("Requested array size exceeds VM limit"));
    }
    check_bytes(len as u64)
}

/// Whether `bytes` more fit in the running execution's room without looking at its account.
#[inline]
pub fn fits(bytes: usize) -> bool {
    (bytes as i64) <= ROOM.get()
}

/// Checks that a string being built may grow to `len` UTF-16 units (`String`, `StringBuilder`).
#[inline]
pub fn check_string(len: usize) -> Result<(), Thrown> {
    if len as u64 > MAX_ARRAY_LENGTH {
        return Err(out_of_memory("Requested array size exceeds VM limit"));
    }
    // Java strings are Latin-1 or UTF-16; charge one byte per unit like a Latin-1 string
    check_growth(len as u64)
}

/// Checks that a collection may grow to `len` elements (a reference each, as a Java
/// collection's backing array).
#[inline]
pub fn check_elements(len: usize) -> Result<(), Thrown> {
    if len < 4096 {
        return Ok(());
    }
    if len as u64 > MAX_ARRAY_LENGTH {
        return Err(out_of_memory("Requested array size exceeds VM limit"));
    }
    check_growth(16u64.saturating_add((len as u64).saturating_mul(std::mem::size_of::<Value>() as u64)))
}

/// Checks a new collection of `len` elements, before it is filled.
#[inline]
pub fn check_new_elements(len: usize) -> Result<(), Thrown> {
    if len < 4096 {
        return Ok(());
    }
    check_array(len as u64, std::mem::size_of::<Value>() as u64)
}

/// The capacity of a `java.lang.StringBuilder` (JDK 27, compact strings) being filled by library
/// code, so text the JDK builds in one can fail where and how it does: an `int` length overflow is
/// `OutOfMemoryError: Required array length <old> + <growth> is too large`, and each buffer it
/// would allocate is checked against [`max_object_bytes`] before the text itself is built.
pub struct JavaSb {
    /// `value.length` in bytes.
    bytes: i32,
    /// 0 Latin-1, 1 UTF-16.
    coder: u32,
    count: i32,
}

impl Default for JavaSb {
    fn default() -> JavaSb {
        JavaSb { bytes: 16, coder: 0, count: 0 }
    }
}

const SOFT_MAX_ARRAY_LENGTH: i32 = i32::MAX - 8;

/// `ArraysSupport.newLength`.
fn new_length(old: i32, min_growth: i32, pref_growth: i32) -> Result<i32, Thrown> {
    let pref = old.wrapping_add(min_growth.max(pref_growth));
    if 0 < pref && pref <= SOFT_MAX_ARRAY_LENGTH {
        return Ok(pref);
    }
    let min = old.wrapping_add(min_growth);
    if min < 0 {
        let mut t = out_of_memory(&format!("Required array length {old} + {min_growth} is too large"));
        t.frames = vec!["java.base/jdk.internal.util.ArraysSupport.hugeLength(ArraysSupport.java:914)".into(), "java.base/jdk.internal.util.ArraysSupport.newLength(ArraysSupport.java:907)".into()];
        return Err(t);
    }
    Ok(min.max(SOFT_MAX_ARRAY_LENGTH))
}

impl JavaSb {
    /// `ensureCapacityNewCoder(…, limit, newCoder)`, with Java's `int` arithmetic.
    fn ensure(&mut self, limit: i32, coder: u32) -> Result<(), Thrown> {
        let needed = (limit as i64) << coder;
        if coder == self.coder && needed <= self.bytes as i64 && needed >= 0 {
            return Ok(());
        }
        let old_cap = self.bytes >> self.coder;
        let cap = if limit.wrapping_sub(old_cap) <= 0 {
            old_cap
        } else {
            let len = new_length(self.bytes, limit.wrapping_shl(coder).wrapping_sub(self.bytes), self.bytes.wrapping_add(2 << coder)).map_err(|mut t| {
                t.frames.push("java.base/java.lang.AbstractStringBuilder.newCapacity(AbstractStringBuilder.java:344)".into());
                t.frames.push("java.base/java.lang.AbstractStringBuilder.ensureCapacityNewCoder(AbstractStringBuilder.java:276)".into());
                t
            })?;
            if len == i32::MAX {
                return Err(out_of_memory("Required length exceeds implementation limit"));
            }
            len >> coder
        };
        let bytes = (cap as u64) << coder;
        // the JDK allocates the new buffer before copying the old one into it
        check_bytes(16 + bytes)?;
        self.bytes = bytes as i32;
        self.coder = coder;
        Ok(())
    }

    fn coder_of(max_char: u32) -> u32 {
        (max_char > 0xFF) as u32
    }

    /// `n` chars appended one or a few at a time (`append(char)`, short strings).
    pub fn append(&mut self, n: usize, max_char: u32) -> Result<(), Thrown> {
        let coder = self.coder | JavaSb::coder_of(max_char);
        let target = self.count as i64 + n as i64;
        if n > 0 && coder != self.coder {
            self.ensure(self.count, coder)?;
        }
        while (self.count as i64) < target {
            let room = (self.bytes >> self.coder) as i64 - self.count as i64;
            if room >= target - self.count as i64 {
                self.count = target as i32;
                break;
            }
            self.count += room as i32;
            self.ensure(self.count.wrapping_add(1), coder)?;
        }
        Ok(())
    }

    /// `repeat(char, count)`: one capacity request for all of them.
    pub fn repeat(&mut self, count: i32, c: u32) -> Result<(), Thrown> {
        if count < 0 {
            return Err(crate::vm::iae(format!("count is negative: {count}")));
        }
        if count == 0 {
            return Ok(());
        }
        let limit = self.count.wrapping_add(count);
        self.ensure(limit, self.coder | JavaSb::coder_of(c)).map_err(|mut t| {
            if !t.frames.is_empty() {
                t.frames.push("java.base/java.lang.AbstractStringBuilder.repeat(AbstractStringBuilder.java:2056)".into());
                t.frames.push("java.base/java.lang.AbstractStringBuilder.repeat(AbstractStringBuilder.java:2100)".into());
                t.frames.push("java.base/java.lang.StringBuilder.repeat(StringBuilder.java:456)".into());
            }
            t
        })?;
        self.count = limit;
        Ok(())
    }
}

/// The largest object a script may build in the current execution, in bytes.
pub fn max_object_bytes() -> usize {
    MAX_OBJECT.get()
}

// ------------------------------------------------------------------------------------ drops

/// Contents of a container being dropped (held only to be dropped).
#[allow(dead_code)]
pub enum Deferred {
    Values(Vec<Value>),
    Map(JIndexMap),
    One(Value),
}

/// Levels dropped recursively before deeper ones are queued.
const MAX_DROP_DEPTH: u32 = 128;

/// Whether dropping `v` may recurse (it holds a container).
#[inline(always)]
pub fn nests(v: &Value) -> bool {
    matches!(v, Value::List(_) | Value::Map(_) | Value::Set(_) | Value::Obj(_))
}

/// Drops a container's contents with bounded native recursion (see the module docs).
pub fn drop_nested(d: Deferred) {
    let depth = DROP_DEPTH.get();
    if depth >= MAX_DROP_DEPTH {
        // queued for the outermost drop; during thread teardown the queue may be gone already,
        // and then the contents drop here
        let rest = DEFERRED.try_with(|q| q.borrow_mut().push(d));
        if let Err(_gone) = rest {
            // `d` was moved into the closure and dropped with it
        }
        return;
    }
    DROP_DEPTH.set(depth + 1);
    drop(d);
    if depth == 0 {
        loop {
            let next = DEFERRED.try_with(|q| q.borrow_mut().pop()).ok().flatten();
            match next {
                Some(n) => drop(n),
                None => break,
            }
        }
    }
    DROP_DEPTH.set(depth);
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::value::JList;
    use std::rc::Rc;
    use thread_heap::Measure;

    /// The number of this thread is a script's account and a measure of roll mysql's: neither finds it changed. (Of scopes
    /// that are dropped. An execution closes its own with nothing passed on: a measure must not span one.)
    #[test]
    fn a_script_and_a_measure_leave_each_other_right() {
        // A script, after which 3000 bytes of it stay: its limit is its own, whatever was held before and is after.
        let script = |held_before: usize| {
            let scope = MemoryScope::enter(1 << 20);
            assert_eq!(MemoryScope::held(), 0, "{held_before}");
            let kept = vec![1u8; 3000];
            assert!(refill(0).is_ok());
            assert!(refill((1 << 20) - 3000).is_ok());
            assert!(refill((1 << 20) - 2999).is_err());
            // Its room is handed out anew: that is what a measure in the middle of it would stumble over.
            assert_eq!(MemoryScope::held(), 3000);
            drop(scope);
            kept
        };
        // One after the other, both ways round.
        let first = script(0);
        let m = Measure::begin();
        assert_eq!(m.held(), 0);
        let mine = vec![2u8; 70_000];
        assert_eq!(m.held(), 70_000);
        // And a script in the middle of a measure: what it leaves is counted, what it took and gave back isn't.
        let second = script(70_000);
        assert_eq!(m.held(), 73_000);
        drop(second);
        assert_eq!(m.held(), 70_000);
        // One that ends by a panic leaves the same.
        let failed = std::panic::catch_unwind(|| {
            let _scope = MemoryScope::enter(1 << 20);
            let _gone = vec![3u8; 5000];
            std::panic::resume_unwind(Box::new(()));
        });
        assert!(failed.is_err());
        drop(failed);
        assert_eq!(m.held(), 70_000);
        drop(mine);
        assert_eq!(m.held(), 0);
        // What is from before the measure is no credit.
        drop(first);
        assert_eq!(m.held(), 0);
        let more = vec![4u8; 100];
        assert_eq!(m.held(), 100);
        drop(more);
        drop(script(0));
    }

    /// The other way about has no right answer: it says so.
    #[test]
    #[cfg(debug_assertions)]
    #[should_panic = "a script keeps its account"]
    fn no_measure_in_the_middle_of_a_script() {
        let _scope = MemoryScope::enter(0);
        Measure::begin();
    }

    #[test]
    fn deep_lists_drop_without_recursion() {
        // on a small stack: a recursive drop of a million levels would overflow it
        std::thread::Builder::new()
            .stack_size(256 * 1024)
            .spawn(|| {
                let mut v = JList::array_list(Vec::new());
                for _ in 0..1_000_000 {
                    v = JList::array_list(vec![v]);
                }
                drop(v);
                let mut m = Value::Map(Rc::new(crate::value::JMap::hash_map()));
                for _ in 0..200_000 {
                    let n = crate::value::JMap::hash_map();
                    n.insert_raw(Value::str("a"), m);
                    m = Value::Map(Rc::new(n));
                }
                drop(m);
            })
            .unwrap()
            .join()
            .unwrap();
    }

    #[test]
    fn stack_scope_limits_and_restores() {
        assert!(!stack_exhausted());
        {
            let _s = StackScope::enter(64 * 1024, 1 << 20);
            assert!(!stack_exhausted());
            fn deep(n: u32) -> u32 {
                if stack_exhausted() {
                    return n;
                }
                let pad = [n as u8; 512];
                std::hint::black_box(&pad);
                deep(n + 1) + std::hint::black_box(0)
            }
            let levels = deep(0);
            assert!(levels > 10 && levels < 1000, "{levels}");
            assert_eq!(max_object_bytes(), 1 << 20);
            assert!(check_bytes(2 << 20).is_err());
        }
        assert!(!stack_exhausted());
        assert_eq!(max_object_bytes(), DEFAULT_MAX_OBJECT_BYTES);
    }

    /// What a host call allocates isn't looked at against the limit while it runs, nor counted
    /// after; a result the script keeps ([`hosted`]) is charged by what the account holds net,
    /// and left out of the limit.
    #[test]
    fn host_calls_and_the_account() {
        let _scope = MemoryScope::enter(1 << 20);
        let inside = paused(|| {
            let big = std::hint::black_box(vec![0u8; 4 << 20]);
            let ok = refill(0).is_ok() && check_bytes(1 << 10).is_ok();
            drop(big);
            ok
        });
        assert!(inside && refill(0).is_ok());
        let before = MemoryScope::held();
        let kept = hosted(|| std::hint::black_box(vec![0u8; 2 << 20]));
        assert!(MemoryScope::exempt() >= 2 << 20 && MemoryScope::held() - before >= 2 << 20);
        assert!(refill(0).is_ok());
        drop(kept);
    }

    #[test]
    fn array_limits_follow_the_jvm() {
        let e = check_array(MAX_ARRAY_LENGTH + 1, 1).unwrap_err();
        assert_eq!(e.message.as_deref(), Some("Requested array size exceeds VM limit"));
        let e = check_array(1 << 30, 8).unwrap_err();
        assert_eq!(e.message.as_deref(), Some("Java heap space"));
        assert!(check_array(1 << 20, 8).is_ok());
    }
}
