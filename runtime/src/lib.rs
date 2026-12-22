//! Bare-metal runtime for the rust-p2w native (Pico 2 W) backend.
//!
//! This implements the `p2w_*` ABI the LLVM emitter (`rust-p2w/src/llvm.rs`)
//! calls — see `PICO_BACKEND.md`. The emitter is representation-agnostic; **this
//! crate owns the value representation and the allocator.** It's `no_std` for the
//! device (`thumbv8m.main-none-eabihf`) and compiled to a static library that
//! links against the emitted IR in the toolchain phase. The logic is pure, so it
//! host-tests under plain `cargo test`.
//!
//! ## Value representation — tagged `i32` (2-bit tag)
//! A Python value is one 32-bit word (pointer-width on the RP2350; matches
//! MicroPython/V8-SMI — see the value-model note):
//! - `0b01` → **small int**, payload `v >> 2` (signed, 30-bit; bignum promotion
//!   on overflow is a TODO).
//! - `0b00` → **heap pointer** (objects are ≥4-byte aligned, so the low bits are
//!   free); the object header carries a type tag (str/list/dict/float). An
//!   `f64` can't be inline (too wide for the tagged `i32`), so floats are boxed.
//! - `0b10` → **immediate singleton**: `None`, `False`, `True`.
//!
//! Implemented: int/bool/None/float values, arithmetic (`+ - * / // % **`, neg)
//! with int→float promotion, comparisons, truthiness, `not`, `print`, and the
//! heap types (strings/lists/dicts/iterators) on a bump+free-list allocator with
//! ref-counting. Float `**`/formatting use the no_std `libm` crate (also device-
//! ready). TODO: bignum promotion, scientific-notation float repr.

#![cfg_attr(not(test), no_std)]

/// An encoded Python value.
pub type Value = i32;

const TAG_MASK: i32 = 0b11;
/// Heap-pointer tag — used once the heap value types (str/list/dict) land.
#[allow(dead_code)]
const TAG_PTR: i32 = 0b00;
const TAG_INT: i32 = 0b01;
const TAG_SPECIAL: i32 = 0b10;

/// Immediate singletons (kind in the upper bits, `TAG_SPECIAL` in the low two).
const V_NONE: Value = TAG_SPECIAL; // kind 0
const V_FALSE: Value = (1 << 2) | TAG_SPECIAL; // kind 1
const V_TRUE: Value = (2 << 2) | TAG_SPECIAL; // kind 2

/// 30-bit small-int range (bignum promotion beyond this is a TODO).
const INT_MIN: i64 = -(1 << 29);
const INT_MAX: i64 = (1 << 29) - 1;

fn is_int(v: Value) -> bool {
    v & TAG_MASK == TAG_INT || (is_heap(v) && obj_tag(v) == T_INT)
}

fn as_int(v: Value) -> i64 {
    if v & TAG_MASK == TAG_INT {
        (v >> 2) as i64 // inline 30-bit small int
    } else {
        rd((v as usize) + 8) as i32 as i64 // boxed full-width i32
    }
}

/// Allocate a boxed full-width `i32` (for values outside the inline range).
fn int_alloc(n: i32) -> Value {
    let p = alloc(8 + 4); // [tag][rc][i32]
    wr(p, T_INT);
    wr(p + 4, 1);
    live_inc();
    wr(p + 8, n as u32);
    p as Value
}

/// Encode an integer. Wraps to `i32` (the value model's int width), then uses the
/// inline 30-bit form when it fits, else a heap box — never truncates the i32.
fn make_int(n: i64) -> Value {
    let n = n as i32; // i32 wraparound, matching native unboxed-int arithmetic
    if (INT_MIN..=INT_MAX).contains(&(n as i64)) {
        ((n) << 2) | TAG_INT
    } else {
        int_alloc(n)
    }
}

fn make_bool(b: bool) -> Value {
    if b { V_TRUE } else { V_FALSE }
}

/// Numeric view of int/bool (Python treats `True`/`False` as `1`/`0`), or None
/// for non-numeric values.
fn num(v: Value) -> Option<i64> {
    if is_int(v) {
        Some(as_int(v))
    } else if v == V_TRUE {
        Some(1)
    } else if v == V_FALSE {
        Some(0)
    } else {
        None
    }
}

// --- heap: a static arena + first-fit free list ----------------------------
//
// Heap values are tagged pointers (`TAG_PTR`, low 2 bits 0): the value IS a
// 4-byte-aligned **offset** into the arena (an offset, not a raw machine
// pointer, so it fits `i32` identically on the 32-bit device and a 64-bit test
// host). Object layout at offset `p`: [tag u32][refcount u32][len u32][data...].
// Allocation is first fit from a free list of blocks, splitting and merging
// them (see "The allocator" below), else bumps a cursor. Reset-per-run
// reclaims everything at once; ref counting (retain/release) reclaims
// mid-run. Strings are the first heap type; lists/dicts follow.

// Kani models the whole arena array symbolically — 64K cells is hours of
// solver time, and the allocator invariants are size-independent, so the
// proofs run against a small arena.
#[cfg(kani)]
const HEAP_SIZE: usize = 2048;
#[cfg(not(kani))]
const HEAP_SIZE: usize = 64 * 1024; // device build tunes this to available SRAM

#[cfg(not(target_arch = "wasm32"))]
#[unsafe(no_mangle)]
static mut HEAP: [u8; HEAP_SIZE] = [0; HEAP_SIZE];

// wasm32 (browser / component builds): the arena claims pages at the current
// end of linear memory on first allocation and grows on demand — the static
// array would cap browser programs at the device budget, and writing past a
// static array is UB, not growth. Pages never shrink (wasm has none), so
// BASE/CAP deliberately survive `heap_reset`.
#[cfg(target_arch = "wasm32")]
static mut ARENA_BASE: usize = 0;
#[cfg(target_arch = "wasm32")]
static mut ARENA_CAP: usize = 0;
static mut CURSOR: usize = 4; // offset 0 is reserved (never a valid object)
static mut FREELIST: usize = 0; // head block offset, 0 = empty
// Live heap-object count (births − frees). The RC acceptance gate: a finished
// program with balanced retain/release must end at 0. See tools/native_run.sh.
static mut LIVE: i32 = 0;
// Cumulative allocation count (objects + buffers). Lets the run-oracle measure
// the FBIP drop-reuse win (an in-place map does zero allocations).
static mut ALLOCS: i32 = 0;
/// High-water mark of `LIVE` — peak simultaneous heap objects. The metric that
/// precise (last-use) drops improve: total allocations stay the same, but values
/// die sooner, so fewer are ever alive at once. Resets with the heap.
static mut PEAK: i32 = 0;

/// The message table shared with the compiler front-end (`src/messages.rs`,
/// consts only, `no_std`-clean) — one copy of every diagnostic's text, so this
/// runtime cannot drift from the WASM backend's words. Same sharing pattern
/// as the test hosts' `js_string_host.rs`. (dead_code: this backend uses the
/// entries it can fill — several need names only the front-end knows.)
#[path = "../../src/messages.rs"]
#[allow(dead_code)]
mod messages;

/// Exact decimal rounding (`round(x, n)`, `format(x, ".nf")`), shared with
/// the compiler's hosts by path like `messages.rs`: no `std`, no allocation,
/// so the board rounds 2.675 to 2.67 exactly as the browser and CPython do.
#[path = "../../src/decimal.rs"]
mod decimal;

/// Correctly rounded math, ported from CORE-MATH (src/crmath_core.rs, and
/// NOTICE), shared with the Stepper and the browser's generated math so all
/// three give the same bits.
#[allow(dead_code)]
mod crmath {
    /// Exact fused multiply-add. In tests under Miri, std's (same bits):
    /// libm's checks the CPU with inline assembly, which Miri cannot run.
    #[cfg(not(all(miri, test)))]
    #[inline(always)]
    fn fma(a: f64, b: f64, c: f64) -> f64 {
        libm::fma(a, b, c)
    }
    #[cfg(all(miri, test))]
    #[inline(always)]
    fn fma(a: f64, b: f64, c: f64) -> f64 {
        a.mul_add(b, c)
    }
    /// IEEE square root, correctly rounded.
    #[cfg(not(all(miri, test)))]
    #[inline(always)]
    fn sqrt(x: f64) -> f64 {
        libm::sqrt(x)
    }
    #[cfg(all(miri, test))]
    #[inline(always)]
    fn sqrt(x: f64) -> f64 {
        x.sqrt()
    }
    include!("../../src/crmath_core.rs");
}

/// Object type tags (in the header's first word).
const T_STR: u32 = 1;
/// A boxed `f64`: layout `[tag][rc][f64 (8 bytes)]`. Floats can't be inline —
/// an `f64` doesn't fit a tagged `i32` — so they're heap values, matching the
/// browser backend's `$FLOAT` struct (the two backends stay at parity).
const T_FLOAT: u32 = 5;
/// A boxed full-width `i32`: layout `[tag][rc][i32]`. Used when an int doesn't
/// fit the 30-bit inline range, so the int type covers the whole `i32` (matching
/// the value model's unboxed `i32`) instead of silently truncating.
const T_INT: u32 = 6;

fn heap_base() -> *mut u8 {
    #[cfg(not(target_arch = "wasm32"))]
    {
        &raw mut HEAP as *mut u8
    }
    // Set by the first alloc's ensure_capacity; no heap value can exist (and
    // so no rd/wr can run) before that.
    #[cfg(target_arch = "wasm32")]
    unsafe {
        ARENA_BASE as *mut u8
    }
}

/// Make offsets up to `need_end` addressable. Off wasm32 the arena is the
/// fixed array; on wasm32 grow linear memory, with slack so a growing list
/// doesn't pay a memory.grow per append. False = genuinely out of memory.
fn ensure_capacity(need_end: usize) -> bool {
    #[cfg(not(target_arch = "wasm32"))]
    {
        need_end <= HEAP_SIZE
    }
    #[cfg(target_arch = "wasm32")]
    unsafe {
        if ARENA_BASE == 0 {
            ARENA_BASE = core::arch::wasm32::memory_size(0) * 65536;
        }
        if need_end <= ARENA_CAP {
            return true;
        }
        let want = (need_end - ARENA_CAP).div_ceil(65536);
        let slack = (ARENA_CAP / 65536).clamp(4, 64);
        for pages in [want.max(slack), want] {
            if core::arch::wasm32::memory_grow(0, pages) != usize::MAX {
                ARENA_CAP += pages * 65536;
                return true;
            }
        }
        false
    }
}

fn rd(off: usize) -> u32 {
    unsafe { core::ptr::read_unaligned(heap_base().add(off) as *const u32) }
}
fn wr(off: usize, v: u32) {
    unsafe { core::ptr::write_unaligned(heap_base().add(off) as *mut u32, v) }
}
fn rd_byte(off: usize) -> u8 {
    unsafe { *heap_base().add(off) }
}
fn wr_byte(off: usize, b: u8) {
    unsafe { *heap_base().add(off) = b }
}

fn align4(n: usize) -> usize {
    (n + 3) & !3
}

/// Reset the arena (run-to-completion reclamation; also resets between tests).
pub fn heap_reset() {
    unsafe {
        CURSOR = 4;
        FREELIST = 0;
        LIVE = 0;
        ALLOCS = 0;
        PEAK = 0;
    }
}

/// One heap object was born (refcount initialized to 1).
fn live_inc() {
    unsafe {
        LIVE += 1;
        if LIVE > PEAK {
            PEAK = LIVE;
        }
    }
}
/// One heap object was freed.
fn live_dec() {
    unsafe { LIVE -= 1 }
}

/// Number of live heap objects right now (births − frees). The run-oracle calls
/// this at program exit: a leak-free program with correct RC returns 0.
#[unsafe(no_mangle)]
pub extern "C" fn p2w_live() -> i32 {
    unsafe { LIVE }
}

/// Extract a raw `i32` from a boxed value — the unbox half of the value model's
/// boundary (the box half is `p2w_int`). Traps on a non-int (a runtime
/// TypeError). See VALUE_MODEL.md.
#[unsafe(no_mangle)]
pub extern "C" fn p2w_unbox_int(v: Value) -> i32 {
    try_unbox_int(v).unwrap_or(0)
}

fn try_unbox_int(v: Value) -> R<i32> {
    if !is_int(v) {
        return Err(raise_type(&messages::TYPE_NOT_AN_INTEGER, type_label(v)));
    }
    Ok(as_int(v) as i32)
}

/// Cumulative allocations so far (objects + buffers). Resets with the heap.
#[unsafe(no_mangle)]
pub extern "C" fn p2w_allocs() -> i32 {
    unsafe { ALLOCS }
}

/// Peak simultaneous live heap objects (the `LIVE` high-water mark) — what
/// precise drops shrink on a memory-tight device. Resets with the heap.
#[unsafe(no_mangle)]
pub extern "C" fn p2w_peak() -> i32 {
    unsafe { PEAK }
}

/// Whether `v` is a heap object with refcount 1 (uniquely owned) — the FBIP
/// reuse test: a unique value can be mutated in place since no one else can
/// observe it. Inline/non-heap values are never "unique" (nothing to reuse).
#[unsafe(no_mangle)]
pub extern "C" fn p2w_unique(v: Value) -> bool {
    is_heap(v) && rd(v as usize + 4) == 1
}

/// Assign-site drop-reuse guard: can `v` be overwritten in place as an
/// `n`-element collection of `tag`? Requires the right tag (a Boxed slot could
/// hold *anything* — a string must never be setindex'd), unique ownership, and
/// the exact length (the literal's element count).
fn can_reuse(v: Value, tag: u32, n: i32) -> bool {
    is_heap(v) && rd(v as usize) == tag && rd(v as usize + 4) == 1 && rd(v as usize + 8) == n as u32
}

/// `v` is a unique n-element boxed list — safe to overwrite element-wise.
#[unsafe(no_mangle)]
pub extern "C" fn p2w_can_reuse_list(v: Value, n: i32) -> bool {
    can_reuse(v, T_LIST, n)
}

/// `v` is a unique n-element packed int array — safe to overwrite in place.
#[unsafe(no_mangle)]
pub extern "C" fn p2w_can_reuse_iarray(v: Value, n: i32) -> bool {
    can_reuse(v, T_IARRAY, n)
}

/// `v` is a unique n-element packed float array — safe to overwrite in place.
#[unsafe(no_mangle)]
pub extern "C" fn p2w_can_reuse_farray(v: Value, n: i32) -> bool {
    can_reuse(v, T_FARRAY, n)
}

/// `x = x + b` — the append/extend drop-reuse. CONSUMES `a` (the slot's old
/// value: reused in place or released); BORROWS `b` (like `p2w_add`'s args).
///
/// Unique-string append writes `b`'s bytes into `a`'s spare block capacity
/// (the allocator's size header makes capacity knowable) — zero allocation —
/// or reallocates with 2× slack so subsequent appends land in place
/// (amortized O(1), the CPython refcount-1 trick). Unique-list concat pushes
/// `b`'s elements into `a`'s buffer. `a != b` guards self-append (`s + s`
/// passes the same pointer twice at rc 1); ANY other live reference implies
/// rc >= 2, so the uniqueness test alone makes aliasing fall back to the
/// plain copy path with identical semantics.
#[unsafe(no_mangle)]
pub extern "C" fn p2w_add_assign(a: Value, b: Value) -> Value {
    or_zero(try_add_assign(a, b))
}

fn try_add_assign(a: Value, b: Value) -> R<Value> {
    demote(a);
    demote(b); // packed -> list (see demote)
    // Unique string append.
    if is_heap(a)
        && obj_tag(a) == T_STR
        && rd(a as usize + 4) == 1
        && a != b
        && is_heap(b)
        && obj_tag(b) == T_STR
    {
        let (la, lb) = (str_len(a), str_len(b));
        let need = 12 + la + lb;
        // Usable bytes in a's block (at least what was asked for).
        let cap = payload_capacity(a as usize);
        if cap >= need {
            for i in 0..lb {
                wr_byte(a as usize + 12 + la + i, str_byte(b, i));
            }
            wr(a as usize + 8, (la + lb) as u32);
            return Ok(a); // in place: no allocation, a's bytes never copied
        }
        // Grow with slack so the next appends land in place.
        let p = alloc(need * 2);
        wr(p, T_STR);
        wr(p + 4, 1);
        live_inc();
        wr(p + 8, (la + lb) as u32);
        for i in 0..la {
            wr_byte(p + 12 + i, str_byte(a, i));
        }
        for i in 0..lb {
            wr_byte(p + 12 + la + i, str_byte(b, i));
        }
        p2w_release(a);
        return Ok(p as Value);
    }
    // Unique list extend: push b's elements into a's existing buffer.
    if is_heap(a)
        && obj_tag(a) == T_LIST
        && rd(a as usize + 4) == 1
        && a != b
        && is_heap(b)
        && obj_tag(b) == T_LIST
    {
        let ao = a as usize;
        for i in 0..coll_len(b as usize) {
            list_push(ao, owned(list_get(b as usize, i)));
        }
        return Ok(a);
    }
    // Fallback: plain add, then release the consumed old value (a no-op for
    // inline scalars). If the add fails, x keeps it: it isn't consumed.
    let r = try_add(a, b)?;
    p2w_release(a);
    Ok(r)
}

/// The `+` of `target += value`, when the old value is ours to consume
/// (the `x = x + b` reuse path). On a list it extends THAT list, shared or
/// not, and hands it back: every other name for it sees the change, as in
/// CPython's `list.__iadd__`. Anything else is `p2w_add_assign`. CONSUMES
/// `a`, BORROWS `b`.
#[unsafe(no_mangle)]
pub extern "C" fn p2w_iadd_assign(a: Value, b: Value) -> Value {
    or_zero(try_iadd_assign(a, b))
}

fn try_iadd_assign(a: Value, b: Value) -> R<Value> {
    demote(a);
    demote(b);
    if is_heap(a) && obj_tag(a) == T_LIST && is_heap(b) && obj_tag(b) == T_LIST {
        list_extend_impl(a, b)?; // reads b's length once: `xs += xs` doubles once
        return Ok(a);
    }
    try_add_assign(a, b)
}

/// The `+` of `target += value` where the old value is borrowed (a
/// parameter, an index, an attribute). Like `p2w_iadd_assign`, but BORROWS
/// both and returns an owned value: the same list, retained.
#[unsafe(no_mangle)]
pub extern "C" fn p2w_iadd(a: Value, b: Value) -> Value {
    or_zero(try_iadd(a, b))
}

fn try_iadd(a: Value, b: Value) -> R<Value> {
    demote(a);
    demote(b);
    if is_heap(a) && obj_tag(a) == T_LIST && is_heap(b) && obj_tag(b) == T_LIST {
        list_extend_impl(a, b)?;
        p2w_retain(a);
        return Ok(a);
    }
    try_add(a, b)
}

/// `a OP= b` (`*=`, `-=`, `|=`, `&=`, `^=`) after the base operator gave
/// `r`. A list, set or dict on the left takes r's contents and is the result, so
/// every other name for it sees the change (CPython's `__imul__`,
/// `__ior__`, ...); anything else is `r`. BORROWS `a`, CONSUMES `r`,
/// returns an owned value.
///
/// The two collection headers swap their length, capacity and buffer, so
/// no element is copied; releasing `r` then frees a's old elements.
#[unsafe(no_mangle)]
pub extern "C" fn p2w_inplace(a: Value, r: Value) -> Value {
    demote(a);
    if a != r
        && is_heap(a)
        && is_heap(r)
        && !is_frozen(a)
        && matches!(obj_tag(a), T_LIST | T_SET | T_DICT)
        && obj_tag(a) == obj_tag(r)
    {
        let (ao, ro) = (a as usize, r as usize);
        for off in [8, 12, 16] {
            let x = rd(ao + off);
            wr(ao + off, rd(ro + off));
            wr(ro + off, x);
        }
        p2w_release(r);
        p2w_retain(a);
        return a;
    }
    r
}

/// `str(v)` — the value's display form as a fresh heap string. Runs the print
/// formatter twice: once to size the buffer, once to fill it (no_std, no Vec).
#[unsafe(no_mangle)]
pub extern "C" fn p2w_str_of(v: Value) -> Value {
    or_zero(try_str_of(v))
}

fn try_str_of(v: Value) -> R<Value> {
    if is_heap(v) && obj_tag(v) == T_STR {
        return Ok(owned(v)); // text is its own str()
    }
    let mut text = Text::new();
    write_value(v, &mut |b| text.push(b))?;
    Ok(text.finish())
}

/// `repr(v)` as a fresh string: `write_repr`, the form containers print
/// their items in (strings quoted). Borrows `v`.
#[unsafe(no_mangle)]
pub extern "C" fn p2w_repr_of(v: Value) -> Value {
    or_zero(try_repr_of(v))
}

fn try_repr_of(v: Value) -> R<Value> {
    let mut text = Text::new();
    write_repr(v, &mut |b| text.push(b))?;
    Ok(text.finish())
}

/// Resolve Python slice bounds against `len`: apply the `V_NONE` defaults and
/// clamp explicit indices per CPython's PySlice_AdjustIndices. Traps on
/// `step == 0`. Returns `(start, stop, step)`.
fn slice_bounds(len: i64, start_v: Value, stop_v: Value, step_v: Value) -> R<(i64, i64, i64)> {
    let step = if step_v == V_NONE { 1 } else { as_int(step_v) };
    if step == 0 {
        return Err(raise(&messages::VALUE_SLICE_STEP_ZERO));
    }
    let adjust = |raw: i64| -> i64 {
        let mut i = raw;
        if i < 0 {
            i += len;
            if i < 0 {
                i = if step < 0 { -1 } else { 0 };
            }
        } else if i >= len {
            i = if step < 0 { len - 1 } else { len };
        }
        i
    };
    let start = if start_v == V_NONE {
        if step < 0 { len - 1 } else { 0 }
    } else {
        adjust(as_int(start_v))
    };
    let stop = if stop_v == V_NONE {
        if step < 0 { -1 } else { len }
    } else {
        adjust(as_int(stop_v))
    };
    Ok((start, stop, step))
}

/// `obj[start:stop:step]` for lists and strings — Python slice semantics: each
/// bound is `V_NONE` when omitted, indices may be negative, and a negative step
/// reverses. Returns a fresh list/string (owning retained elements for a list).
/// An instance gets `obj.__getitem__(slice(start, stop, step))`, as in CPython.
#[unsafe(no_mangle)]
pub extern "C" fn p2w_slice(obj: Value, start_v: Value, stop_v: Value, step_v: Value) -> Value {
    or_zero(try_slice(obj, start_v, stop_v, step_v))
}

fn try_slice(obj: Value, start_v: Value, stop_v: Value, step_v: Value) -> R<Value> {
    demote(obj); // packed -> list (see demote)
    if is_obj(obj) {
        let s = call_make_slice(start_v, stop_v, step_v)?;
        if s != 0 {
            let s = Held(s);
            return call_obj_op(OP_GETITEM, obj, s.0); // borrows both
        }
    }
    if !(is_heap(obj) && matches!(obj_tag(obj), T_STR | T_LIST)) {
        return Err(raise_type(
            &messages::TYPE_NOT_SUBSCRIPTABLE,
            type_label(obj),
        ));
    }
    let o = obj as usize;
    let len = rd(o + 8) as i64; // element/byte count (same offset for str and list)
    let (start, stop, step) = slice_bounds(len, start_v, stop_v, step_v)?;
    let take = |i: i64| if step > 0 { i < stop } else { i > stop };

    Ok(if obj_tag(obj) == T_STR {
        // Two passes (no_std, no Vec): size the result, then fill it.
        let mut n = 0usize;
        let mut i = start;
        while take(i) {
            n += 1;
            i += step;
        }
        let p = alloc(12 + n);
        wr(p, T_STR);
        wr(p + 4, 1);
        live_inc();
        wr(p + 8, n as u32);
        let mut j = 0usize;
        let mut i = start;
        while take(i) {
            wr_byte(p + 12 + j, str_byte(obj, i as usize));
            j += 1;
            i += step;
        }
        p as Value
    } else {
        let result = coll_new(T_LIST);
        let mut i = start;
        while take(i) {
            list_push(result as usize, owned(list_get(o, i as usize)));
            i += step;
        }
        result
    })
}

/// `x = xs[a:b:c]` where the old value is ours — the slice drop-reuse.
/// CONSUMES `obj` (reused in place or released); the bounds are borrowed
/// values (`V_NONE` when omitted), like `p2w_slice`'s.
///
/// A unique string compacts the taken bytes into its own buffer and a unique
/// list keeps the taken elements (releasing the dropped ones) and compacts
/// its element buffer — zero allocation, and the shrunken length leaves the
/// block's capacity as slack for a later `p2w_add_assign`. In-place is only
/// taken for `step >= 1`, where write index `j` never passes read index
/// `start + j*step` (a negative step reads backward into already-overwritten
/// cells). Shared values, negative steps, and non-sliceable values fall back
/// to `p2w_slice` + release with identical semantics — any other live
/// reference implies rc >= 2, so the uniqueness test alone keeps aliasing on
/// the copy path.
#[unsafe(no_mangle)]
pub extern "C" fn p2w_slice_assign(
    obj: Value,
    start_v: Value,
    stop_v: Value,
    step_v: Value,
) -> Value {
    or_zero(try_slice_assign(obj, start_v, stop_v, step_v))
}

fn try_slice_assign(obj: Value, start_v: Value, stop_v: Value, step_v: Value) -> R<Value> {
    demote(obj); // packed -> list (see demote)
    if is_heap(obj) && matches!(obj_tag(obj), T_STR | T_LIST) && rd(obj as usize + 4) == 1 {
        let o = obj as usize;
        let len = rd(o + 8) as i64;
        let (start, stop, step) = slice_bounds(len, start_v, stop_v, step_v)?;
        if step >= 1 {
            if obj_tag(obj) == T_STR {
                let mut j = 0i64;
                let mut i = start;
                while i < stop {
                    wr_byte(o + 12 + j as usize, str_byte(obj, i as usize));
                    j += 1;
                    i += step;
                }
                wr(o + 8, j as u32);
            } else {
                // One forward pass: move each taken element down (ownership
                // moves with the pointer), release the dropped ones.
                let taken = |i: i64| i >= start && i < stop && (i - start) % step == 0;
                let mut j = 0usize;
                for k in 0..len {
                    let v = list_get(o, k as usize);
                    if taken(k) {
                        list_set_at(o, j, v);
                        j += 1;
                    } else {
                        p2w_release(v);
                    }
                }
                set_len(o, j);
            }
            return Ok(obj);
        }
    }
    // If it fails, x keeps its old value: it isn't consumed.
    let r = try_slice(obj, start_v, stop_v, step_v)?;
    p2w_release(obj);
    Ok(r)
}

/// Extract a raw `f64` from a boxed value (the unbox half for floats). Accepts a
/// boxed int too (Python int→float promotion); traps otherwise.
#[unsafe(no_mangle)]
pub extern "C" fn p2w_unbox_float(v: Value) -> f64 {
    try_unbox_float(v).unwrap_or(0.0)
}

fn try_unbox_float(v: Value) -> R<f64> {
    Ok(if is_float(v) {
        as_f64(v)
    } else if is_int(v) {
        as_int(v) as f64
    } else {
        return Err(raise_type(&messages::TYPE_EXPECTED_NUMBER, type_label(v)));
    })
}

// --- The allocator ---------------------------------------------------------
//
// Blocks tile [4, CURSOR) with no gaps; above CURSOR is untouched arena.
// Every block starts with a u32 header: its size in bytes (header included,
// a multiple of 4) with two flag bits in the low bits:
//   BLOCK_FREE       this block is free;
//   BLOCK_PREV_FREE  the block just below this one is free.
// A free block also keeps its size in its LAST word (the footer), so the
// block above it can find its start, and links into a doubly linked free
// list through its 2nd and 3rd words: [header][next][prev] ... [footer].
// So the smallest block is MIN_BLOCK = 16 bytes.
//
// Invariants (checked by heap_check in tests):
//   - no two free blocks are adjacent (dealloc merges them), and no free
//     block touches CURSOR (dealloc returns it to the untouched arena);
//   - the free list holds exactly the free blocks.
// Merging is what lets memory freed in pieces of different sizes serve a
// later, larger request: without it, a program whose allocation sizes vary
// (growing lists, string building) ran out of a 64 KB arena early.

const BLOCK_FREE: u32 = 1;
const BLOCK_PREV_FREE: u32 = 2;
const BLOCK_FLAGS: u32 = BLOCK_FREE | BLOCK_PREV_FREE;
const MIN_BLOCK: usize = 16;

/// The size of the block at `b`, header included.
fn block_size(b: usize) -> usize {
    (rd(b) & !BLOCK_FLAGS) as usize
}

/// Usable bytes in the block whose payload starts at `payload_off`.
fn payload_capacity(payload_off: usize) -> usize {
    block_size(payload_off - 4) - 4
}

/// Set or clear BLOCK_PREV_FREE on the block at `b`, if there is one.
fn set_prev_free(b: usize, on: bool) {
    if b < unsafe { CURSOR } {
        let h = rd(b);
        let h = if on {
            h | BLOCK_PREV_FREE
        } else {
            h & !BLOCK_PREV_FREE
        };
        wr(b, h);
    }
}

fn freelist_push(b: usize) {
    unsafe {
        wr(b + 4, FREELIST as u32);
        wr(b + 8, 0);
        if FREELIST != 0 {
            wr(FREELIST + 8, b as u32);
        }
        FREELIST = b;
    }
}

fn freelist_unlink(b: usize) {
    let next = rd(b + 4) as usize;
    let prev = rd(b + 8) as usize;
    if prev == 0 {
        unsafe { FREELIST = next };
    } else {
        wr(prev + 4, next as u32);
    }
    if next != 0 {
        wr(next + 8, prev as u32);
    }
}

/// Make the block at `b` (whose lower neighbour is in use) a free block of
/// `size` bytes, on the free list, and tell the block above it.
fn make_free(b: usize, size: usize) {
    wr(b, size as u32 | BLOCK_FREE);
    wr(b + size - 4, size as u32);
    freelist_push(b);
    set_prev_free(b + size, true);
}

/// Allocate `payload` bytes; returns the payload offset. NEVER returns 0:
/// exhaustion traps with a message (silent-0 corrupted the heap head or hung
/// list growth — the spectralnorm anomaly). The block's u32 header sits just
/// before the payload.
fn alloc(payload: usize) -> usize {
    let need = align4(4 + payload).max(MIN_BLOCK);
    unsafe {
        ALLOCS += 1;
        // First fit from the free list, splitting off a usable remainder.
        let mut cur = FREELIST;
        while cur != 0 {
            let size = block_size(cur);
            if size >= need {
                freelist_unlink(cur);
                // A free block's lower neighbour is always in use, so the
                // allocated block's BLOCK_PREV_FREE is clear.
                if size - need >= MIN_BLOCK {
                    wr(cur, need as u32);
                    make_free(cur + need, size - need);
                } else {
                    wr(cur, size as u32);
                    set_prev_free(cur + size, false);
                }
                return cur + 4;
            }
            cur = rd(cur + 4) as usize;
        }
        // Bump. No free block touches CURSOR, so the lower neighbour is in
        // use.
        let blk = CURSOR;
        if !ensure_capacity(blk + need) {
            stop("out of memory");
        }
        wr(blk, need as u32);
        CURSOR = blk + need;
        blk + 4
    }
}

/// Free the block whose payload starts at `payload_off`, merging it with
/// free neighbours, and returning it to the untouched arena if it ends at
/// CURSOR.
fn dealloc(payload_off: usize) {
    let mut b = payload_off - 4;
    let mut size = block_size(b);
    let below_free = rd(b) & BLOCK_PREV_FREE != 0;
    unsafe {
        let above = b + size;
        if above < CURSOR && rd(above) & BLOCK_FREE != 0 {
            freelist_unlink(above);
            size += block_size(above);
        }
        if below_free {
            let below_size = rd(b - 4) as usize; // the footer
            b -= below_size;
            freelist_unlink(b);
            size += below_size;
        }
        if b + size == CURSOR {
            CURSOR = b;
        } else {
            make_free(b, size);
        }
    }
}

/// Walk the heap and assert the allocator's invariants (tests).
#[cfg(test)]
fn heap_check() {
    let cursor = unsafe { CURSOR };
    unsafe {
        let mut b = 4;
        let mut free_blocks = 0;
        let mut prev_free = false;
        while b < cursor {
            let h = rd(b);
            let size = block_size(b);
            assert!(size >= MIN_BLOCK && size.is_multiple_of(4), "block size");
            assert!(b + size <= cursor, "block inside the heap");
            let free = h & BLOCK_FREE != 0;
            assert_eq!(h & BLOCK_PREV_FREE != 0, prev_free, "PREV_FREE bit");
            if free {
                assert!(!prev_free, "two adjacent free blocks");
                assert_eq!(rd(b + size - 4) as usize, size, "footer");
                assert!(b + size < cursor, "a free block touches CURSOR");
                free_blocks += 1;
            }
            prev_free = free;
            b += size;
        }
        assert_eq!(b, cursor, "blocks tile the heap");
        let mut n = 0;
        let mut prev = 0;
        let mut cur = FREELIST;
        while cur != 0 {
            assert!(rd(cur) & BLOCK_FREE != 0, "free list holds a used block");
            assert_eq!(rd(cur + 8) as usize, prev, "free list back link");
            n += 1;
            assert!(n <= free_blocks, "free list longer than the free blocks");
            prev = cur;
            cur = rd(cur + 4) as usize;
        }
        assert_eq!(n, free_blocks, "every free block is on the free list");
    }
}

fn is_heap(v: Value) -> bool {
    v != 0 && (v & TAG_MASK) == TAG_PTR
}

fn obj_tag(v: Value) -> u32 {
    rd(v as usize) & TAG_KIND
}

/// The tag word's low byte says what kind of object this is.
const TAG_KIND: u32 = 0xff;
/// Set in a set's tag word: a frozenset. It reads as a set everywhere
/// (`obj_tag` is still T_SET); what would change a set asks `is_frozen`.
const TAG_FROZEN: u32 = 0x100;

fn is_frozen(v: Value) -> bool {
    is_heap(v) && rd(v as usize) == (T_SET | TAG_FROZEN)
}

/// Make the fresh set `set` a frozenset. Takes it and gives it back.
#[unsafe(no_mangle)]
pub extern "C" fn p2w_frozenset(set: Value) -> Value {
    if is_heap(set) && obj_tag(set) == T_SET {
        wr(set as usize, T_SET | TAG_FROZEN);
    }
    set
}

/// A new empty set of the kind `like` is: the result of a set operation
/// is a frozenset when its left side is one.
fn set_like(like: usize) -> Value {
    let r = coll_new(T_SET);
    if is_frozen(like as Value) {
        wr(r as usize, T_SET | TAG_FROZEN);
    }
    r
}

fn str_len(v: Value) -> usize {
    rd(v as usize + 8) as usize
}

fn str_byte(v: Value, i: usize) -> u8 {
    rd_byte(v as usize + 12 + i)
}

/// Allocate a string object from raw bytes (refcount starts at 1).
fn str_alloc(bytes: &[u8]) -> Value {
    let p = alloc(12 + bytes.len());
    wr(p, T_STR);
    wr(p + 4, 1);
    live_inc();
    wr(p + 8, bytes.len() as u32);
    for (i, &b) in bytes.iter().enumerate() {
        wr_byte(p + 12 + i, b);
    }
    p as Value
}

/// ASCII-only whitespace test (space, tab, LF, CR) — same four bytes as the
/// WASM backend's `$is_space`, not Rust's fuller `u8::is_ascii_whitespace`
/// (which also treats form-feed/vertical-tab as space), to keep both
/// backends agreeing on where a string gets cut.
fn is_ascii_space(c: u8) -> bool {
    c == 32 || c == 9 || c == 10 || c == 13
}

/// Allocate a string of `n` bytes, each produced by `f(i)` in ascending
/// order — `str_alloc`'s write loop, generalized to a transform instead of
/// a source slice, since `no_std` (device builds) has no `Vec` to stage one
/// in first.
fn str_alloc_sized(n: usize, mut f: impl FnMut(usize) -> u8) -> Value {
    let p = alloc(12 + n);
    wr(p, T_STR);
    wr(p + 4, 1);
    live_inc();
    wr(p + 8, n as u32);
    for i in 0..n {
        wr_byte(p + 12 + i, f(i));
    }
    p as Value
}

/// `str.upper()`/`str.lower()` — ASCII-only case shift, byte-for-byte (a
/// non-ASCII UTF-8 byte is always >= 0x80 and never equals an ASCII
/// upper/lower-case letter, so no decoding is needed). BORROWS `v`; returns
/// a fresh owned string of the same byte length.
fn str_case_shift(v: Value, upper: bool) -> Value {
    str_alloc_sized(str_len(v), |i| {
        let c = str_byte(v, i);
        if upper && (97..=122).contains(&c) {
            c - 32
        } else if !upper && (65..=90).contains(&c) {
            c + 32
        } else {
            c
        }
    })
}

/// `str.strip()`/`.lstrip()`/`.rstrip()` — drop leading/trailing ASCII
/// whitespace. BORROWS `v`; returns a fresh owned string.
fn str_strip(v: Value, left: bool, right: bool) -> Value {
    let n = str_len(v);
    let mut start = 0usize;
    let mut end = n;
    if left {
        while start < end && is_ascii_space(str_byte(v, start)) {
            start += 1;
        }
    }
    if right {
        while end > start && is_ascii_space(str_byte(v, end - 1)) {
            end -= 1;
        }
    }
    str_alloc_sized(end - start, |i| str_byte(v, start + i))
}

/// `s.strip(chars)` / `lstrip(chars)` / `rstrip(chars)` — drop leading
/// and/or trailing CODE POINTS that occur in `chars`. `chars` None is the
/// whitespace strip. BORROWS both.
fn str_strip_chars(v: Value, chars: Value, left: bool, right: bool) -> R<Value> {
    if chars == V_NONE {
        return Ok(str_strip(v, left, right));
    }
    if !(is_heap(chars) && obj_tag(chars) == T_STR) {
        return Err(raise_type(&messages::TYPE_STRIP_ARG, type_label(chars)));
    }
    let set = str_as_str(chars);
    let mut s = str_as_str(v);
    if left {
        s = s.trim_start_matches(|c| set.contains(c));
    }
    if right {
        s = s.trim_end_matches(|c| set.contains(c));
    }
    Ok(str_alloc(s.as_bytes()))
}

/// `s.ljust(w, fill)` (kind 0) / `rjust` (1) / `center` (2). Width counts
/// code points. CPython's center puts the odd extra fill on the left when
/// the width is odd: left = pad // 2 + (pad & width & 1). BORROWS all.
fn str_just(v: Value, width: Value, fill: Value, kind: u8) -> R<Value> {
    let fill: &[u8] = if fill == V_NONE {
        b" "
    } else if is_heap(fill) && obj_tag(fill) == T_STR && str_cp_len(fill) == 1 {
        str_as_str(fill).as_bytes()
    } else {
        return Err(raise(&messages::TYPE_FILL_CHAR));
    };
    let w = as_int(width);
    let n = str_cp_len(v) as i64;
    if w <= n {
        return Ok(str_alloc(str_as_str(v).as_bytes()));
    }
    let pad = (w - n) as usize;
    let left = match kind {
        0 => 0,
        1 => pad,
        _ => pad / 2 + (pad & w as usize & 1),
    };
    let body = str_as_str(v).as_bytes();
    let fw = fill.len();
    let lb = left * fw;
    Ok(str_alloc_sized(body.len() + pad * fw, |i| {
        if i < lb {
            fill[i % fw]
        } else if i < lb + body.len() {
            body[i - lb]
        } else {
            fill[(i - lb - body.len()) % fw]
        }
    }))
}

/// `str.capitalize()` — first byte upper, the rest lower. BORROWS `v`.
fn str_capitalize(v: Value) -> Value {
    str_alloc_sized(str_len(v), |i| {
        let c = str_byte(v, i);
        if i == 0 {
            if (97..=122).contains(&c) { c - 32 } else { c }
        } else if (65..=90).contains(&c) {
            c + 32
        } else {
            c
        }
    })
}

/// `str.title()` — first letter of each ASCII-alpha run upper, the rest
/// lower. BORROWS `v`. `str_alloc_sized` calls its closure with `i` in
/// strictly ascending order, so the captured `prev_alpha` sees each byte
/// exactly once, in order — the same sequential pass `$str_title` runs.
fn str_title(v: Value) -> Value {
    let mut prev_alpha = false;
    str_alloc_sized(str_len(v), |i| {
        let c = str_byte(v, i);
        let is_alpha = (65..=90).contains(&c) || (97..=122).contains(&c);
        let out = if !is_alpha {
            c
        } else if prev_alpha {
            if (65..=90).contains(&c) { c + 32 } else { c }
        } else if (97..=122).contains(&c) {
            c - 32
        } else {
            c
        };
        prev_alpha = is_alpha;
        out
    })
}

/// `str.split([sep])` — `sep` absent/`None`: split on ASCII-whitespace runs,
/// no empty tokens. `sep` given: split on each literal occurrence, empty
/// tokens KEPT (Python's rule); an empty `sep` returns the whole string as
/// a one-element list — this project's own simplification (not CPython's
/// `ValueError`), matching the WASM backend's `$str_split` exactly. BORROWS
/// `v`/`sep`; returns an owned list of owned strings.
fn str_split(v: Value, sep: Option<Value>) -> R<Value> {
    if sep.is_some_and(|s| str_len(s) == 0) {
        return Err(raise(&messages::VALUE_EMPTY_SEPARATOR));
    }
    let lst = coll_new(T_LIST);
    let n = str_len(v);
    match sep {
        None => {
            let mut i = 0usize;
            while i < n {
                while i < n && is_ascii_space(str_byte(v, i)) {
                    i += 1;
                }
                if i >= n {
                    break;
                }
                let start = i;
                while i < n && !is_ascii_space(str_byte(v, i)) {
                    i += 1;
                }
                list_push(
                    lst as usize,
                    str_alloc_sized(i - start, |k| str_byte(v, start + k)),
                );
            }
        }
        Some(sepv) => {
            let sl = str_len(sepv);
            {
                let mut start = 0usize;
                let mut i = 0usize;
                while i + sl <= n {
                    let matched = (0..sl).all(|k| str_byte(v, i + k) == str_byte(sepv, k));
                    if matched {
                        list_push(
                            lst as usize,
                            str_alloc_sized(i - start, |k| str_byte(v, start + k)),
                        );
                        i += sl;
                        start = i;
                    } else {
                        i += 1;
                    }
                }
                list_push(
                    lst as usize,
                    str_alloc_sized(n - start, |k| str_byte(v, start + k)),
                );
            }
        }
    }
    Ok(lst)
}

/// `sep.join(iterable)` — join the string elements of any Python-indexable
/// iterable with `sep` between them, via the same generic `p2w_len`/
/// `p2w_index` a `for`-loop already uses (matching `$str_join`, which uses
/// `$py_len`/`$py_index` the same way). Traps if any element isn't a
/// string. BORROWS `sep`/`it`; returns a fresh owned string. Two passes
/// (size, then fill) since `no_std` has no `Vec` to stage the pieces in.
fn str_join(sep: Value, it: Value) -> R<Value> {
    let cnt = as_int(try_len(it)?) as usize;
    let sl = str_len(sep);
    let mut total = 0usize;
    for i in 0..cnt {
        let held = Held(try_index(it, p2w_int(i as i32))?);
        let e = held.0;
        if !(is_heap(e) && obj_tag(e) == T_STR) {
            return Err(raise_named(
                &messages::TYPE_JOIN_ITEM,
                [
                    ("index", Fill::Num(i as i32)),
                    ("type", Fill::Word(type_label(e))),
                ],
            ));
        }
        total += str_len(e);
    }
    if cnt > 1 {
        total += sl * (cnt - 1);
    }
    let p = alloc(12 + total);
    wr(p, T_STR);
    wr(p + 4, 1);
    live_inc();
    let out = Held(p as Value);
    wr(p + 8, total as u32);
    let mut pos = 0usize;
    for i in 0..cnt {
        if i > 0 {
            for k in 0..sl {
                wr_byte(p + 12 + pos, str_byte(sep, k));
                pos += 1;
            }
        }
        let held = Held(try_index(it, p2w_int(i as i32))?);
        let e = held.0;
        let elen = str_len(e);
        for k in 0..elen {
            wr_byte(p + 12 + pos, str_byte(e, k));
            pos += 1;
        }
    }
    Ok(out.give())
}

/// Does `sub` (length `sl`) occur in `v` starting at byte offset `pos`?
/// Shared by find/count/replace/starts/ends, mirroring `$str_match_at`.
fn str_match_at(v: Value, pos: usize, sub: Value, sl: usize) -> bool {
    (0..sl).all(|k| str_byte(v, pos + k) == str_byte(sub, k))
}

/// Byte index of the first occurrence of `sub` in `v`, or -1. An empty
/// `sub` matches at 0 (CPython's rule: `"abc".find("") == 0`).
fn str_find_idx(v: Value, sub: Value) -> i64 {
    let n = str_len(v);
    let sl = str_len(sub);
    let mut i = 0usize;
    while i + sl <= n {
        if str_match_at(v, i, sub, sl) {
            return i as i64;
        }
        i += 1;
    }
    -1
}

/// Non-overlapping occurrences of `sub` in `v`. An empty `sub` counts every
/// gap between bytes plus the two ends — CPython's `"abc".count("") == 4`.
fn str_count_sub(v: Value, sub: Value) -> i64 {
    let n = str_len(v);
    let sl = str_len(sub);
    if sl == 0 {
        return (n + 1) as i64;
    }
    let mut i = 0usize;
    let mut cnt = 0i64;
    while i + sl <= n {
        if str_match_at(v, i, sub, sl) {
            cnt += 1;
            i += sl;
        } else {
            i += 1;
        }
    }
    cnt
}

/// `str.startswith(p)`/`.endswith(p)`. BORROWS both; returns a bool Value.
fn str_starts_ends(v: Value, p: Value, at_start: bool) -> Value {
    let n = str_len(v);
    let pl = str_len(p);
    if pl > n {
        return V_FALSE;
    }
    let at = if at_start { 0 } else { n - pl };
    if str_match_at(v, at, p, pl) {
        V_TRUE
    } else {
        V_FALSE
    }
}

/// `str.isdigit()`/`.isalpha()` — non-empty and every byte in the class.
/// BORROWS `v`; returns a bool Value.
fn str_is_class(v: Value, in_class: impl Fn(u8) -> bool) -> Value {
    let n = str_len(v);
    if n == 0 {
        return V_FALSE;
    }
    for i in 0..n {
        if !in_class(str_byte(v, i)) {
            return V_FALSE;
        }
    }
    V_TRUE
}

/// `str.replace(old, new)` — every non-overlapping occurrence of `old`
/// swapped for `new`. An empty `old` is lenient: returns the original
/// unchanged (not CPython's "insert `new` between every char" rule — this
/// project's own simplification, matching `$str_replace` exactly). BORROWS
/// all three; returns a fresh owned string (or the same object, retained,
/// for the empty-`old` case).
fn str_replace(v: Value, old: Value, new: Value) -> Value {
    let n = str_len(v);
    let ol = str_len(old);
    let nl = str_len(new);
    if ol == 0 {
        return owned(v);
    }
    let mut cnt = 0usize;
    let mut i = 0usize;
    while i + ol <= n {
        if str_match_at(v, i, old, ol) {
            cnt += 1;
            i += ol;
        } else {
            i += 1;
        }
    }
    // cnt matches, each consuming `ol` non-overlapping bytes of `v` (so
    // cnt*ol <= n), replaced by `nl` bytes each.
    let total = (n - cnt * ol) + cnt * nl;
    let p = alloc(12 + total);
    wr(p, T_STR);
    wr(p + 4, 1);
    live_inc();
    wr(p + 8, total as u32);
    let mut src = 0usize;
    let mut pos = 0usize;
    while src < n {
        if src + ol <= n && str_match_at(v, src, old, ol) {
            for k in 0..nl {
                wr_byte(p + 12 + pos, str_byte(new, k));
                pos += 1;
            }
            src += ol;
        } else {
            wr_byte(p + 12 + pos, str_byte(v, src));
            pos += 1;
            src += 1;
        }
    }
    p as Value
}

/// `str.zfill(w)` — pad with leading zeros to `w`, keeping a leading `+`/`-`
/// sign in front of the zeros rather than after. BORROWS `v`.
fn str_zfill(v: Value, w: usize) -> Value {
    let n = str_len(v);
    if n >= w {
        return owned(v);
    }
    let pad = w - n;
    let first = if n > 0 { str_byte(v, 0) } else { 0 };
    let has_sign = first == b'+' || first == b'-';
    str_alloc_sized(w, |i| {
        if has_sign {
            if i == 0 {
                first
            } else if i < 1 + pad {
                b'0'
            } else {
                str_byte(v, i - pad)
            }
        } else if i < pad {
            b'0'
        } else {
            str_byte(v, i - pad)
        }
    })
}

/// `x.count(v)` — structural-equality count on a list/tuple, or the
/// substring count on a string, matching `$py_count`'s dispatch. BORROWS
/// both.
fn py_count(recv: Value, v: Value) -> R<Value> {
    if is_heap(recv) && matches!(obj_tag(recv), T_LIST | T_TUPLE) {
        let o = recv as usize;
        let n = coll_len(o);
        let mut cnt = 0i64;
        for i in 0..n {
            if value_eq(list_get(o, i), v)? {
                cnt += 1;
            }
        }
        return Ok(make_int(cnt));
    }
    Ok(make_int(str_count_sub(recv, v)))
}

/// `x.index(v)` — first index of an element (list/tuple) or substring
/// (str); `ValueError` if absent, matching `$py_index_of`'s dispatch.
/// BORROWS both.
fn py_index_of(recv: Value, v: Value) -> R<Value> {
    if is_heap(recv) && matches!(obj_tag(recv), T_LIST | T_TUPLE) {
        let o = recv as usize;
        let n = coll_len(o);
        for i in 0..n {
            if value_eq(list_get(o, i), v)? {
                return Ok(make_int(i as i64));
            }
        }
        return Err(raise(&messages::VALUE_NOT_IN_SEQUENCE));
    }
    let idx = str_find_idx(recv, v);
    if idx < 0 {
        return Err(raise(&messages::VALUE_NOT_IN_SEQUENCE));
    }
    Ok(make_int(idx))
}

/// `list.sort()` — in-place insertion sort, reusing the same `value_lt`
/// comparator `sorted()`/`min`/`max` already use (lexicographic for two
/// strings, else numeric; mixed-type traps there too).
fn list_sort_inplace(o: usize) -> R<()> {
    // Sort a copy, so that comparing two items it can't compare leaves the
    // list as it was. It also can't see a list that `__lt__` is changing.
    let copy = Held(coll_new(T_LIST));
    let n = coll_len(o);
    for i in 0..n {
        list_push(copy.0 as usize, owned(list_get(o, i)));
    }
    sort_items(copy.0 as usize, false, |v| v)?;
    // The same items in another order: each place keeps one reference.
    for i in 0..n {
        list_set_at(o, i, list_get(copy.0 as usize, i));
    }
    Ok(())
}

/// Insertion sort, stable, of the list at `o` by `key(item)`. After an error it
/// still holds each item once, in some order.
fn sort_items(o: usize, reverse: bool, key: impl Fn(Value) -> Value) -> R<()> {
    for i in 1..coll_len(o) {
        let item = list_get(o, i);
        let mut j = i;
        let result = loop {
            if j == 0 {
                break Ok(());
            }
            let prev = list_get(o, j - 1);
            let moves = if reverse {
                value_lt(key(prev), key(item))
            } else {
                value_lt(key(item), key(prev))
            };
            match moves {
                Ok(true) => list_set_at(o, j, prev),
                Ok(false) => break Ok(()),
                Err(e) => break Err(e),
            }
            j -= 1;
        };
        list_set_at(o, j, item); // back in, error or not
        result?;
    }
    Ok(())
}

/// `list.reverse()` — in-place swap from both ends inward.
fn list_reverse_inplace(o: usize) {
    let n = coll_len(o);
    if n == 0 {
        return;
    }
    let mut lo = 0usize;
    let mut hi = n - 1;
    while lo < hi {
        let tmp = list_get(o, lo);
        list_set_at(o, lo, list_get(o, hi));
        list_set_at(o, hi, tmp);
        lo += 1;
        hi -= 1;
    }
}

/// `list.extend(it)` — append every element of any Python-indexable
/// iterable, via the same generic `p2w_len`/`p2w_index` `join`/`for` use.
/// Does NOT release `it` itself (the caller does, same as any other
/// transferred argument) — only consumes its elements.
fn list_extend_impl(recv: Value, it: Value) -> R<()> {
    let n = as_int(try_len(it)?) as usize;
    for i in 0..n {
        let e = try_index(it, p2w_int(i as i32))?;
        list_push(recv as usize, e);
    }
    Ok(())
}

/// `list.insert(idx, x)` — insert before `idx`, clamped like Python
/// (negative counts from the end, floored at 0; past the end clamps to a
/// trailing append). `x` is stored directly (ownership transfers in).
fn list_insert_impl(recv: usize, idx: i64, x: Value) {
    let n = coll_len(recv) as i64;
    let mut idx = idx;
    if idx < 0 {
        idx += n;
        if idx < 0 {
            idx = 0;
        }
    }
    if idx > n {
        idx = n;
    }
    let idx = idx as usize;
    let n = n as usize;
    ensure_cap(recv, n + 1, n, 4);
    let mut j = n;
    while j > idx {
        list_set_at(recv, j, list_get(recv, j - 1));
        j -= 1;
    }
    list_set_at(recv, idx, x);
    set_len(recv, n + 1);
}

/// `dict.update(other)` — merge another dict's pairs in, overwriting on a
/// shared key (via `dict_set`'s own merge rule). `other`'s own pairs are
/// retained copies (it keeps its originals), matching `$dict_update`
/// sharing references under GC. BORROWS `other` (the caller releases it).
fn dict_update_impl(recv: Value, other: Value) -> R<()> {
    if !(is_heap(other) && obj_tag(other) == T_DICT) {
        if is_heap(other) && matches!(obj_tag(other), T_STR | T_LIST | T_SET | T_TUPLE) {
            return Err(raise(&messages::TYPE_UPDATE_PAIRS));
        }
        return Err(raise_type(
            &messages::TYPE_OBJ_NOT_ITERABLE,
            type_label(other),
        ));
    }
    let oo = other as usize;
    for i in 0..coll_len(oo) {
        let k = owned(dict_key(oo, i));
        let v = owned(dict_val(oo, i));
        dict_set(recv as usize, k, v)?;
    }
    Ok(())
}

/// `a | b` for dicts: a new dict with a's pairs, then b's (b wins on a
/// shared key, which keeps its place from a). Borrows both.
fn dict_merge(a: usize, b: usize) -> R<Value> {
    let r = Held(coll_new(T_DICT));
    for o in [a, b] {
        for i in 0..coll_len(o) {
            dict_set(r.0 as usize, owned(dict_key(o, i)), owned(dict_val(o, i)))?;
        }
    }
    Ok(r.give())
}

/// `dict.clear()` — release every key/value, then empty in place.
fn dict_clear_impl(o: usize) {
    for i in 0..coll_len(o) {
        p2w_release(dict_key(o, i));
        p2w_release(dict_val(o, i));
    }
    set_len(o, 0);
}

/// `dict.setdefault(key[, default])` — `d[key]` if present (releasing the
/// now-redundant `key`/`default`, returning a fresh owned reference to the
/// existing value); else inserts `key: default` and returns `default`
/// (retained once more — the dict keeps one reference, the caller gets
/// another). `default` is `V_NONE` when the 1-arg form omits it (matching
/// `dict.get`'s own split between `p2w_method1`/`p2w_method2`).
fn dict_setdefault_impl(recv: Value, key: Value, default: Value) -> R<Value> {
    let (key, default) = (Held(key), Held(default));
    let o = recv as usize;
    if let Some(i) = dict_find(o, key.0)? {
        return Ok(owned(dict_val(o, i)));
    }
    let ret = Held(owned(default.0));
    dict_set(o, key.give(), default.give())?;
    Ok(ret.give())
}

/// `dict.keys()`/`.values()`/`.items()` — a fresh list of (retained) keys,
/// values, or `(key, value)` tuples, matching `$dict_view`'s three modes
/// (`which` 0/1/2).
fn dict_view_impl(d: Value, which: u32) -> Value {
    let o = d as usize;
    let r = coll_new(T_LIST);
    for i in 0..coll_len(o) {
        let elem = match which {
            0 => owned(dict_key(o, i)),
            1 => owned(dict_val(o, i)),
            _ => {
                let tup = coll_new(T_TUPLE);
                list_push(tup as usize, owned(dict_key(o, i)));
                list_push(tup as usize, owned(dict_val(o, i)));
                tup
            }
        };
        list_push(r as usize, elem);
    }
    r
}

/// `int(x)` — identity for ints, truncates floats toward zero, True/False →
/// 1/0, and parses strings (optional surrounding whitespace, optional sign,
/// decimal digits — CPython's accepted shape). BORROWS `v`; returns owned.
/// Mirrors the WAT backend's `$py_int` so both backends agree.
/// A float toward zero as a whole number, as `int()` gives it. Infinity and
/// nan have none, and one past 32 bits is an overflow like any other whole
/// number that is.
fn float_to_int(x: f64) -> R<i64> {
    if x.is_nan() {
        return Err(raise(&messages::INT_FROM_NAN));
    }
    if x.is_infinite() {
        return Err(raise(&messages::INT_FROM_INFINITY));
    }
    let n = libm::trunc(x);
    if n < f64::from(i32::MIN) || n > f64::from(i32::MAX) {
        return Err(raise(&messages::INT_OVERFLOW));
    }
    Ok(n as i64)
}

#[unsafe(no_mangle)]
pub extern "C" fn p2w_int_of(v: Value) -> Value {
    or_zero(try_int_of(v))
}

fn try_int_of(v: Value) -> R<Value> {
    if is_int(v) {
        return Ok(make_int(as_int(v)));
    }
    if v == V_TRUE {
        return Ok(make_int(1));
    }
    if v == V_FALSE {
        return Ok(make_int(0));
    }
    if is_float(v) {
        return Ok(make_int(float_to_int(as_f64(v))?));
    }
    if is_heap(v) && obj_tag(v) == T_STR {
        let (mut i, mut j) = (0usize, str_len(v));
        while i < j && str_byte(v, i).is_ascii_whitespace() {
            i += 1;
        }
        while j > i && str_byte(v, j - 1).is_ascii_whitespace() {
            j -= 1;
        }
        let mut neg = false;
        if i < j && matches!(str_byte(v, i), b'+' | b'-') {
            neg = str_byte(v, i) == b'-';
            i += 1;
        }
        if i == j {
            return Err(raise_text(&messages::VALUE_INT_PARSE, v));
        }
        let mut n: i64 = 0;
        while i < j {
            let b = str_byte(v, i);
            if !b.is_ascii_digit() {
                return Err(raise_text(&messages::VALUE_INT_PARSE, v));
            }
            n = n * 10 + (b - b'0') as i64;
            // i32 is the value model's int width; -2^31 is reachable only
            // through the negative sign, so allow one past MAX while digits
            // accumulate — the SIGNED check below settles the boundary.
            // (The old check alone let int('2147483648') wrap to -2^31.)
            if n > i32::MAX as i64 + 1 {
                return Err(raise(&messages::INT_OVERFLOW));
            }
            i += 1;
        }
        let val = if neg { -n } else { n };
        if val > i32::MAX as i64 || val < i32::MIN as i64 {
            return Err(raise(&messages::INT_OVERFLOW));
        }
        return Ok(make_int(val));
    }
    Err(raise_type(&messages::TYPE_EXPECTED_NUMBER, type_label(v)))
}

// --- floats (heap-boxed f64) -----------------------------------------------

fn is_float(v: Value) -> bool {
    is_heap(v) && obj_tag(v) == T_FLOAT
}

/// Byte-wise string less-than. UTF-8 byte order equals code-point order, so
/// this matches Python's `<` on strings.
fn str_lt(a: Value, b: Value) -> bool {
    let (la, lb) = (str_len(a), str_len(b));
    let n = if la < lb { la } else { lb };
    for i in 0..n {
        let (ca, cb) = (str_byte(a, i), str_byte(b, i));
        if ca != cb {
            return ca < cb;
        }
    }
    la < lb
}

fn as_f64(v: Value) -> f64 {
    unsafe { core::ptr::read_unaligned(heap_base().add(v as usize + 8) as *const f64) }
}

/// Box an `f64` on the heap (refcount starts at 1).
fn float_alloc(x: f64) -> Value {
    let p = alloc(8 + 8); // [tag][rc][f64]
    wr(p, T_FLOAT);
    wr(p + 4, 1);
    live_inc();
    unsafe { core::ptr::write_unaligned(heap_base().add(p + 8) as *mut f64, x) };
    p as Value
}

fn as_handle(v: Value) -> i32 {
    rd(v as usize + 8) as i32
}

/// Box a file handle on the heap (refcount starts at 1).
fn file_alloc(handle: i32) -> Value {
    let p = alloc(8 + 4); // [tag][rc][handle]
    wr(p, T_FILE);
    wr(p + 4, 1);
    live_inc();
    wr(p + 8, handle as u32);
    p as Value
}

/// `open(name[, mode])` — a handle wrapped as a `T_FILE` value, or a trap
/// (`FileNotFoundError`, naming the file) when the host refuses `name`. No
/// `try`/`except` exists yet to catch it — same reason `with` doesn't need
/// `try`/`finally` (see `parser.rs`'s `with_stmt`): nothing can trap and
/// keep running afterward regardless. BORROWS `name`/`mode`.
///
/// Split from the `extern "C"` wrapper below so a trap here can be tested
/// with `#[should_panic]` — a panic can't unwind out of an `extern "C"` fn
/// (it aborts the process instead), the same reason this file's arithmetic
/// traps are pinned by calling `numeric` directly rather than `p2w_mul`.
fn raise_file_text(what: &'static str, v: Value) -> Raised {
    raise_named(
        &messages::TYPE_FILE_TEXT,
        [
            ("what", Fill::Word(what)),
            ("type", Fill::Word(type_label(v))),
        ],
    )
}

fn open_impl(name: Value, mode: Value) -> R<Value> {
    if !(is_heap(name) && obj_tag(name) == T_STR) {
        return Err(raise_file_text("a file's name", name));
    }
    if !(is_heap(mode) && obj_tag(mode) == T_STR) {
        return Err(raise_file_text("a file's mode", mode));
    }
    let n = str_as_str(name);
    let m = str_as_str(mode);
    let handle =
        unsafe { p2w_host_file_open(n.as_ptr(), n.len() as i32, m.as_ptr(), m.len() as i32) };
    if handle < 0 {
        return Err(raise_text(&messages::FILE_NOT_FOUND, name));
    }
    Ok(file_alloc(handle))
}

#[unsafe(no_mangle)]
pub extern "C" fn p2w_open(name: Value, mode: Value) -> Value {
    or_zero(try_open(name, mode))
}

fn try_open(name: Value, mode: Value) -> R<Value> {
    open_impl(name, mode)
}

/// `recv.__exit__(a, b, c)` on a file — the hand-written bypass for method
/// calls past 2 arguments, which native doesn't generically support
/// (`p2w_method3` doesn't exist). Reached only when no class in the program
/// defines `__exit__` itself (llvm.rs's own compile-time check — the only
/// way the compiler ever emits a call here; see `method_call`), so a
/// non-file receiver here means a stray same-named call with no class
/// behind it: trap cleanly rather than guess. BORROWS `recv`; `a`/`b`/`c`
/// are transferred (released here like any other method's owned
/// arguments) — always `None` in practice (the `with`-statement desugar's
/// own exc info), but released generically regardless of what's passed.
#[unsafe(no_mangle)]
pub extern "C" fn p2w_file_exit(recv: Value, a: Value, b: Value, c: Value) -> Value {
    or_zero(try_file_exit(recv, a, b, c))
}

fn try_file_exit(recv: Value, a: Value, b: Value, c: Value) -> R<Value> {
    let _ours = [Held(a), Held(b), Held(c)];
    if !(is_heap(recv) && obj_tag(recv) == T_FILE) {
        return Err(raise_named(
            &messages::ATTR_MISSING,
            [
                ("type", Fill::Word(type_label(recv))),
                ("name", Fill::Word("__exit__")),
            ],
        ));
    }
    unsafe { p2w_host_file_close(as_handle(recv)) };
    Ok(V_NONE)
}

/// Numeric-as-float view: int/bool widen to `f64`, a float yields its value,
/// anything else is non-numeric. (Our ints are ≤30-bit, so `as f64` is exact.)
fn fnum(v: Value) -> Option<f64> {
    if let Some(n) = num(v) {
        Some(n as f64)
    } else if is_float(v) {
        Some(as_f64(v))
    } else {
        None
    }
}

// --- the p2w_* ABI ---------------------------------------------------------

#[unsafe(no_mangle)]
pub extern "C" fn p2w_int(n: i32) -> Value {
    make_int(n as i64)
}

/// Box a float literal (the emitter passes the IR `double` constant).
#[unsafe(no_mangle)]
pub extern "C" fn p2w_float(x: f64) -> Value {
    float_alloc(x)
}

#[unsafe(no_mangle)]
pub extern "C" fn p2w_bool(b: i32) -> Value {
    make_bool(b != 0)
}

#[unsafe(no_mangle)]
pub extern "C" fn p2w_none() -> Value {
    V_NONE
}

/// Numeric binary op, trapping on non-numeric operands (heap types arrive with
/// the next slice).
fn numeric<F: Fn(i64, i64) -> i64>(a: Value, b: Value, f: F) -> R<Value> {
    Ok(match (num(a), num(b)) {
        (Some(x), Some(y)) => {
            // Whole numbers are 32-bit. `make_int` wraps deliberately for
            // internal uses (hashes, indices), but PROGRAM-VISIBLE arithmetic
            // must not: a silently wrong answer is the worst failure a teaching
            // language can produce, and the WASM backend traps here. One
            // behaviour on every target.
            let r = f(x, y);
            if r > i32::MAX as i64 || r < i32::MIN as i64 {
                return Err(raise(&messages::INT_OVERFLOW));
            }
            make_int(r)
        }
        _ => return Err(raise_num2(a, b)),
    })
}

/// Numeric op with int and float variants: if either operand is a float, both
/// promote to `f64` and the result is a boxed float (Python's promotion rule);
/// otherwise it's integer arithmetic.
fn arith<FI: Fn(i64, i64) -> i64, FF: Fn(f64, f64) -> f64>(
    a: Value,
    b: Value,
    fi: FI,
    ff: FF,
) -> R<Value> {
    Ok(if is_float(a) || is_float(b) {
        match (fnum(a), fnum(b)) {
            (Some(x), Some(y)) => float_alloc(ff(x, y)),
            _ => return Err(raise_num2(a, b)),
        }
    } else {
        numeric(a, b, fi)?
    })
}

#[unsafe(no_mangle)]
pub extern "C" fn p2w_add(a: Value, b: Value) -> Value {
    or_zero(try_add(a, b))
}

fn try_add(a: Value, b: Value) -> R<Value> {
    demote(a);
    demote(b); // packed -> list (see demote)
    if is_obj(a) || is_obj(b) {
        return call_obj_op(OP_ADD, a, b);
    }
    // String + string = concatenation; otherwise numeric.
    if is_heap(a) && obj_tag(a) == T_STR && is_heap(b) && obj_tag(b) == T_STR {
        let (la, lb) = (str_len(a), str_len(b));
        let p = alloc(12 + la + lb);
        wr(p, T_STR);
        wr(p + 4, 1);
        live_inc();
        wr(p + 8, (la + lb) as u32);
        for i in 0..la {
            wr_byte(p + 12 + i, str_byte(a, i));
        }
        for i in 0..lb {
            wr_byte(p + 12 + la + i, str_byte(b, i));
        }
        return Ok(p as Value);
    }
    // List + list = a new concatenated list.
    if is_heap(a) && obj_tag(a) == T_LIST && is_heap(b) && obj_tag(b) == T_LIST {
        let r = coll_new(T_LIST);
        let ro = r as usize;
        // The new list gets its own reference to each copied element.
        for i in 0..coll_len(a as usize) {
            list_push(ro, owned(list_get(a as usize, i)));
        }
        for i in 0..coll_len(b as usize) {
            list_push(ro, owned(list_get(b as usize, i)));
        }
        return Ok(r);
    }
    arith(a, b, |x, y| x + y, |x, y| x + y)
}

#[unsafe(no_mangle)]
pub extern "C" fn p2w_sub(a: Value, b: Value) -> Value {
    or_zero(try_sub(a, b))
}

fn try_sub(a: Value, b: Value) -> R<Value> {
    if is_obj(a) || is_obj(b) {
        return call_obj_op(OP_SUB, a, b);
    }
    if both_sets(a, b) {
        return set_difference(a as usize, b as usize); // set difference `a - b`
    }
    arith(a, b, |x, y| x - y, |x, y| x - y)
}

#[unsafe(no_mangle)]
pub extern "C" fn p2w_mul(a: Value, b: Value) -> Value {
    or_zero(try_mul(a, b))
}

fn try_mul(a: Value, b: Value) -> R<Value> {
    demote(a);
    demote(b); // packed -> list (see demote)
    if is_obj(a) || is_obj(b) {
        return call_obj_op(OP_MUL, a, b);
    }
    // Sequence repetition `seq * int` / `int * seq` (str or list, either order).
    // Both operands are borrowed; we return a fresh owned copy.
    if let Some(n) = num(a)
        && is_heap(b)
        && matches!(obj_tag(b), T_STR | T_LIST)
    {
        return Ok(seq_repeat(b, n));
    }
    if let Some(n) = num(b)
        && is_heap(a)
        && matches!(obj_tag(a), T_STR | T_LIST)
    {
        return Ok(seq_repeat(a, n));
    }
    arith(a, b, |x, y| x * y, |x, y| x * y)
}

/// `seq * n` for a borrowed string or list — a fresh owned copy repeated `n`
/// times (`n <= 0` → empty). List elements are shared (retained per copy),
/// exactly like `xs + xs`.
fn seq_repeat(seq: Value, n: i64) -> Value {
    let n = if n < 0 { 0 } else { n as usize };
    let o = seq as usize;
    let len = coll_len(o);
    match obj_tag(seq) {
        T_STR => {
            let total = len * n;
            let p = alloc(12 + total);
            if p == 0 {
                stop("out of memory");
            }
            wr(p, T_STR);
            wr(p + 4, 1);
            live_inc();
            wr(p + 8, total as u32);
            let mut w = 0;
            for _ in 0..n {
                for i in 0..len {
                    wr_byte(p + 12 + w, str_byte(seq, i));
                    w += 1;
                }
            }
            p as Value
        }
        _ => {
            // T_LIST: push a retained reference to each element, n times.
            let out = coll_new(T_LIST);
            let oo = out as usize;
            for _ in 0..n {
                for i in 0..len {
                    list_push(oo, owned(list_get(o, i)));
                }
            }
            out
        }
    }
}

/// True division (`/`) is *always* float in Python: `4 / 2 == 2.0`.
/// Reporters the LLVM backend calls directly from its INLINE fast paths.
///
/// Those paths never reach `numeric`/`p2w_div`, so the checks there could not
/// see them — the emitter now tests and calls these. Both diverge from CPython
/// only in that our whole numbers are 32-bit; the failure is loud either way.
#[unsafe(no_mangle)]
pub extern "C" fn p2w_overflow() -> ! {
    stop(messages::INT_OVERFLOW.text)
}

#[unsafe(no_mangle)]
pub extern "C" fn p2w_zero_div() {
    let _ = raise(&messages::ZERO_DIVISION);
}

/// `raise Class(message)`: stop with `Class: message`, or just `Class` when
/// the message is empty, the last line of CPython's traceback for an
/// uncaught raise. Both are strings: the compiler passes the class name, and
/// the message is already str() of the argument (repr() for KeyError).
#[unsafe(no_mangle)]
pub extern "C" fn p2w_raise(class: Value, message: Value) {
    let msg = if str_len(message) == 0 {
        &messages::RAISED_BARE
    } else {
        &messages::RAISED
    };
    let _ = raise_named(
        msg,
        [("class", Fill::Text(class)), ("text", Fill::Text(message))],
    );
}

#[unsafe(no_mangle)]
pub extern "C" fn p2w_div(a: Value, b: Value) -> Value {
    or_zero(try_div(a, b))
}

fn try_div(a: Value, b: Value) -> R<Value> {
    if is_obj(a) || is_obj(b) {
        return call_obj_op(OP_TRUEDIV, a, b);
    }
    Ok(match (fnum(a), fnum(b)) {
        (Some(x), Some(y)) => {
            if y == 0.0 {
                return Err(raise(&messages::ZERO_DIVISION));
            }
            float_alloc(x / y)
        }
        _ => return Err(raise_num2(a, b)),
    })
}

/// `x` to the power `y`, or CPython's error: `no_answer` for a negative number
/// to a fractional power, `pole` for zero to a negative one. (`**` and
/// `math.pow` name those differently.)
fn checked_pow(
    x: f64,
    y: f64,
    no_answer: &'static messages::Msg,
    pole: &'static messages::Msg,
) -> R<f64> {
    let r = crmath::cr_pow(x, y);
    if r.is_nan() && !x.is_nan() && !y.is_nan() {
        return Err(raise(no_answer));
    }
    if r.is_infinite() && x.is_finite() && y.is_finite() {
        return Err(raise(if x == 0.0 {
            pole
        } else {
            &messages::MATH_RANGE
        }));
    }
    Ok(r)
}

/// Power (`**`): `int ** non-negative int` stays an exact int; everything else
/// (float operand, or negative exponent like `2 ** -1 == 0.5`) is float.
#[unsafe(no_mangle)]
pub extern "C" fn p2w_pow(a: Value, b: Value) -> Value {
    or_zero(try_pow(a, b))
}

fn try_pow(a: Value, b: Value) -> R<Value> {
    if is_obj(a) || is_obj(b) {
        return call_obj_op(OP_POW, a, b);
    }
    if !is_float(a)
        && !is_float(b)
        && let (Some(base), Some(exp)) = (num(a), num(b))
        && exp >= 0
    {
        // 0, 1 and -1 never grow, so they need no loop; any other base
        // overflows within 31 steps.
        let steps = if (-1..=1).contains(&base) && exp > 2 {
            2 - (exp & 1)
        } else {
            exp
        };
        let mut acc: i64 = 1;
        for _ in 0..steps {
            acc *= base;
            if i32::try_from(acc).is_err() {
                p2w_overflow();
            }
        }
        return Ok(make_int(acc));
    }
    Ok(match (fnum(a), fnum(b)) {
        (Some(x), Some(y)) => float_alloc(checked_pow(
            x,
            y,
            &messages::POW_COMPLEX,
            &messages::ZERO_DIVISION,
        )?),
        _ => return Err(raise_num2(a, b)),
    })
}

#[unsafe(no_mangle)]
pub extern "C" fn p2w_floordiv(a: Value, b: Value) -> Value {
    or_zero(try_floordiv(a, b))
}

fn try_floordiv(a: Value, b: Value) -> R<Value> {
    if is_float(a) || is_float(b) {
        return Ok(match (fnum(a), fnum(b)) {
            (Some(x), Some(y)) => {
                if y == 0.0 {
                    return Err(raise(&messages::ZERO_DIVISION));
                }
                float_alloc(libm::floor(x / y))
            }
            _ => return Err(raise_num2(a, b)),
        });
    }
    Ok(match (num(a), num(b)) {
        (Some(_), Some(0)) => return Err(raise(&messages::ZERO_DIVISION)),
        (Some(x), Some(y)) => {
            // -2147483648 // -1 is the one quotient past the 32-bit range;
            // make_int would wrap it back to -2147483648.
            let q = floor_div(x, y);
            if i32::try_from(q).is_err() {
                p2w_overflow();
            }
            make_int(q)
        }
        _ => return Err(raise_num2(a, b)),
    })
}

/// Python's `//` on ints: the quotient rounded DOWN (toward minus
/// infinity), so `7 // -2` is -4. Not Euclidean division, which agrees only
/// for a positive divisor (`div_euclid` gave -3 here).
fn floor_div(x: i64, y: i64) -> i64 {
    let q = x / y;
    if x % y != 0 && ((x < 0) != (y < 0)) {
        q - 1
    } else {
        q
    }
}

/// Python's `%` on ints: the remainder with the DIVISOR's sign, so
/// `7 % -2` is -1, and always `x == (x // y) * y + x % y`.
fn floor_mod(x: i64, y: i64) -> i64 {
    let r = x % y;
    if r != 0 && ((r < 0) != (y < 0)) {
        r + y
    } else {
        r
    }
}

#[unsafe(no_mangle)]
pub extern "C" fn p2w_mod(a: Value, b: Value) -> Value {
    or_zero(try_mod(a, b))
}

fn try_mod(a: Value, b: Value) -> R<Value> {
    if is_float(a) || is_float(b) {
        return Ok(match (fnum(a), fnum(b)) {
            (Some(x), Some(y)) => {
                if y == 0.0 {
                    return Err(raise(&messages::ZERO_DIVISION));
                }
                // Python's `%` takes the divisor's sign: a - floor(a/b)*b.
                float_alloc(x - libm::floor(x / y) * y)
            }
            _ => return Err(raise_num2(a, b)),
        });
    }
    Ok(match (num(a), num(b)) {
        (Some(_), Some(0)) => return Err(raise(&messages::ZERO_DIVISION)),
        (Some(x), Some(y)) => make_int(floor_mod(x, y)),
        _ => return Err(raise_num2(a, b)),
    })
}

#[unsafe(no_mangle)]
pub extern "C" fn p2w_neg(a: Value) -> Value {
    or_zero(try_neg(a))
}

fn try_neg(a: Value) -> R<Value> {
    if is_obj(a) {
        return call_obj_op(OP_NEG, a, V_NONE);
    }
    if is_float(a) {
        return Ok(float_alloc(-as_f64(a)));
    }
    Ok(match num(a) {
        Some(x) => make_int(-x),
        None => return Err(raise_type(&messages::TYPE_EXPECTED_NUMBER, type_label(a))),
    })
}

fn compare<FI: Fn(i64, i64) -> bool, FF: Fn(f64, f64) -> bool>(
    a: Value,
    b: Value,
    fi: FI,
    ff: FF,
) -> R<Value> {
    if is_float(a) || is_float(b) {
        return Ok(match (fnum(a), fnum(b)) {
            (Some(x), Some(y)) => make_bool(ff(x, y)),
            _ => return Err(raise_num2(a, b)),
        });
    }
    Ok(match (num(a), num(b)) {
        (Some(x), Some(y)) => make_bool(fi(x, y)),
        _ => return Err(raise_num2(a, b)),
    })
}

#[unsafe(no_mangle)]
pub extern "C" fn p2w_lt(a: Value, b: Value) -> Value {
    or_zero(try_lt(a, b))
}

fn try_lt(a: Value, b: Value) -> R<Value> {
    if is_obj(a) || is_obj(b) {
        return call_obj_op(OP_LT, a, b);
    }
    if same_seq(a, b) {
        return Ok(make_bool(seq_cmp(a, b, 2)?));
    }
    if both_sets(a, b) {
        let (x, y) = (a as usize, b as usize);
        return Ok(make_bool(set_subset(x, y)? && coll_len(x) < coll_len(y)));
    }
    if both_strs(a, b) {
        return Ok(make_bool(str_lt(a, b)));
    }
    compare(a, b, |x, y| x < y, |x, y| x < y)
}
#[unsafe(no_mangle)]
pub extern "C" fn p2w_le(a: Value, b: Value) -> Value {
    or_zero(try_le(a, b))
}

fn try_le(a: Value, b: Value) -> R<Value> {
    if is_obj(a) || is_obj(b) {
        return call_obj_op(OP_LE, a, b);
    }
    if same_seq(a, b) {
        return Ok(make_bool(seq_cmp(a, b, 3)?));
    }
    if both_sets(a, b) {
        let (x, y) = (a as usize, b as usize);
        return Ok(make_bool(set_subset(x, y)?));
    }
    if both_strs(a, b) {
        return Ok(make_bool(!str_lt(b, a)));
    }
    compare(a, b, |x, y| x <= y, |x, y| x <= y)
}
#[unsafe(no_mangle)]
pub extern "C" fn p2w_gt(a: Value, b: Value) -> Value {
    or_zero(try_gt(a, b))
}

fn try_gt(a: Value, b: Value) -> R<Value> {
    if is_obj(a) || is_obj(b) {
        return call_obj_op(OP_GT, a, b);
    }
    if same_seq(a, b) {
        return Ok(make_bool(seq_cmp(a, b, 4)?));
    }
    if both_sets(a, b) {
        let (x, y) = (a as usize, b as usize);
        return Ok(make_bool(set_subset(y, x)? && coll_len(y) < coll_len(x)));
    }
    if both_strs(a, b) {
        return Ok(make_bool(str_lt(b, a)));
    }
    compare(a, b, |x, y| x > y, |x, y| x > y)
}
#[unsafe(no_mangle)]
pub extern "C" fn p2w_ge(a: Value, b: Value) -> Value {
    or_zero(try_ge(a, b))
}

fn try_ge(a: Value, b: Value) -> R<Value> {
    if is_obj(a) || is_obj(b) {
        return call_obj_op(OP_GE, a, b);
    }
    if same_seq(a, b) {
        return Ok(make_bool(seq_cmp(a, b, 5)?));
    }
    if both_sets(a, b) {
        let (x, y) = (a as usize, b as usize);
        return Ok(make_bool(set_subset(y, x)?));
    }
    if both_strs(a, b) {
        return Ok(make_bool(!str_lt(a, b)));
    }
    compare(a, b, |x, y| x >= y, |x, y| x >= y)
}

/// `a == b` as a value: an instance's __eq__ answers with whatever it
/// returns (NumPy's is an array), as in CPython. `in`, dict keys and the
/// items of two containers being compared only need its truth, and skip
/// the question for the very same object (`value_eq`).
#[unsafe(no_mangle)]
pub extern "C" fn p2w_eq(a: Value, b: Value) -> Value {
    or_zero(try_eq(a, b))
}

fn try_eq(a: Value, b: Value) -> R<Value> {
    if is_obj(a) || is_obj(b) {
        return call_obj_op(OP_EQ, a, b);
    }
    Ok(make_bool(value_eq(a, b)?))
}
/// `a != b`: __ne__ (direct, then reflected), else `not (a == b)` — the
/// generated dispatch's fallback, CPython's default.
#[unsafe(no_mangle)]
pub extern "C" fn p2w_ne(a: Value, b: Value) -> Value {
    or_zero(try_ne(a, b))
}

fn try_ne(a: Value, b: Value) -> R<Value> {
    if is_obj(a) || is_obj(b) {
        return call_obj_op(OP_NE, a, b);
    }
    Ok(make_bool(!value_eq(a, b)?))
}

fn value_eq(a: Value, b: Value) -> R<bool> {
    demote(a);
    demote(b); // packed -> list (see demote)
    // Instances dispatch through the generated __eq__ logic (direct, then
    // reflected, then identity) — this single hook covers `in`, dict-key
    // lookups and items inside `==` at once (`==` on two instances
    // themselves never comes here: see try_eq). The generated identity fallback compares
    // raw values (never calls back here), so this can't recurse.
    if is_obj(a) || is_obj(b) {
        if a == b {
            return Ok(true); // the very same object: CPython doesn't ask
        }
        let r = call_obj_op(OP_EQ, a, b)?;
        let t = p2w_truthy(r);
        p2w_release(r);
        return Ok(t);
    }
    if (is_float(a) || is_float(b))
        && let (Some(x), Some(y)) = (fnum(a), fnum(b))
    {
        return Ok(x == y); // numeric cross-type: 1 == 1.0
    }
    if let (Some(x), Some(y)) = (num(a), num(b)) {
        return Ok(x == y); // int/bool compare numerically (True == 1)
    }
    if is_heap(a) && is_heap(b) && obj_tag(a) == obj_tag(b) {
        let (oa, ob) = (a as usize, b as usize);
        match obj_tag(a) {
            T_STR => {
                let n = coll_len(oa);
                return Ok(n == coll_len(ob) && (0..n).all(|i| str_byte(a, i) == str_byte(b, i)));
            }
            // Tuples compare elementwise like lists; the tag guard above already
            // makes a tuple != a list with the same elements.
            T_LIST | T_TUPLE => {
                let n = coll_len(oa);
                return Ok(
                    n == coll_len(ob) && all(n, |i| value_eq(list_get(oa, i), list_get(ob, i)))?
                );
            }
            T_DICT => {
                let n = coll_len(oa);
                if n != coll_len(ob) {
                    return Ok(false);
                }
                return all(n, |i| match dict_find(ob, dict_key(oa, i))? {
                    Some(j) => value_eq(dict_val(oa, i), dict_val(ob, j)),
                    None => Ok(false),
                });
            }
            T_SET => {
                // Order-independent: same size and every element of `a` is in `b`.
                let n = coll_len(oa);
                return Ok(n == coll_len(ob) && all(n, |i| coll_contains(ob, list_get(oa, i)))?);
            }
            _ => {}
        }
    }
    Ok(a == b) // None == None; identical specials/heap identity
}

/// The first `i` below `n` that `test` accepts. An error in it ends the search.
fn find_first(n: usize, mut test: impl FnMut(usize) -> R<bool>) -> R<Option<usize>> {
    for i in 0..n {
        if test(i)? {
            return Ok(Some(i));
        }
    }
    Ok(None)
}

/// Does `test` accept every `i` below `n`?
fn all(n: usize, mut test: impl FnMut(usize) -> R<bool>) -> R<bool> {
    Ok(find_first(n, |i| Ok(!test(i)?))?.is_none())
}

#[unsafe(no_mangle)]
pub extern "C" fn p2w_truthy(v: Value) -> bool {
    demote(v); // packed -> list (see demote)
    if let Some(n) = num(v) {
        return n != 0;
    }
    if is_float(v) {
        return as_f64(v) != 0.0; // 0.0 and -0.0 are falsy
    }
    if is_heap(v) && matches!(obj_tag(v), T_STR | T_LIST | T_DICT | T_TUPLE | T_SET) {
        return coll_len(v as usize) != 0; // empty string/list/dict/tuple/set is falsy
    }
    v != V_NONE // None is falsy; other heap values are truthy
}

#[unsafe(no_mangle)]
pub extern "C" fn p2w_not(v: Value) -> Value {
    make_bool(!p2w_truthy(v))
}

// --- heap value ABI (strings; lists/dicts follow) --------------------------

/// Build a string value from a UTF-8 buffer (the emitter passes a pointer to a
/// private constant + its length).
///
/// # Safety
/// `ptr` must point to `len` valid bytes.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn p2w_str(ptr: *const u8, len: i32) -> Value {
    let bytes = unsafe { core::slice::from_raw_parts(ptr, len as usize) };
    str_alloc(bytes)
}

// p2w_len / p2w_index / p2w_setindex dispatch over str/list/dict — defined in
// the container section below.

// Refcount inc/dec — the **atomicity swap point**. Single-threaded today
// (non-atomic). For micro-ROS / an RTOS where a value can be shared across
// tasks, these must become atomic (e.g. CAS) and the arena must be locked; the
// rest of the RC machinery is unaffected. The intended invariant is instead to
// keep the interpreter single-threaded and *marshal* values (copy) at the ROS
// boundary — see MEMORY_MANAGEMENT.md.
fn rc_inc(o: usize) {
    wr(o + 4, rd(o + 4) + 1);
}
fn rc_dec(o: usize) -> u32 {
    let n = rd(o + 4) - 1;
    wr(o + 4, n);
    n
}

/// Return `v` as an **owned** reference (retaining if it's a heap value), so a
/// borrowed element handed out by `p2w_index`/iteration becomes the caller's to
/// release. Inline values pass through unchanged.
fn owned(v: Value) -> Value {
    if is_heap(v) {
        rc_inc(v as usize);
    }
    v
}

/// Free one object — the single **free seam**. To bound worst-case latency
/// under an RTOS (a `release` of a large graph cascades into many frees), this
/// can later be made *deferred/incremental*: enqueue the object/children on a
/// pending-drop worklist and process a bounded amount per tick instead of
/// freeing recursively here. When child retain/release lands (the emitter's RC
/// wiring), release children here before `dealloc`.
fn free_object(o: usize) {
    // A container owns one reference to each child, so releasing it releases the
    // children (ownership model: insert transfers the value's ref in; free
    // releases it). This is the cascading free the RTOS note wants to bound.
    match rd(o) & TAG_KIND {
        T_LIST | T_SET | T_TUPLE => {
            for i in 0..coll_len(o) {
                p2w_release(list_get(o, i));
            }
            let d = coll_data(o);
            if d != 0 {
                dealloc(d);
            }
        }
        T_DICT => {
            for i in 0..coll_len(o) {
                p2w_release(dict_key(o, i));
                p2w_release(dict_val(o, i));
            }
            let d = coll_data(o);
            if d != 0 {
                dealloc(d);
            }
        }
        T_OBJECT => {
            // The instance owns one reference per set slot (unset slots are
            // 0, which release ignores); the cascade handles nested objects.
            // Float fields, stored after the slots, hold no references.
            for i in 0..(rd(o + 12) & 0xffff) as usize {
                p2w_release(rd(o + 16 + 4 * i) as Value);
            }
        }
        T_IARRAY | T_FARRAY => {
            // Raw scalar elements carry no refcount — just free the buffer.
            let d = coll_data(o);
            if d != 0 {
                dealloc(d);
            }
        }
        // An iterator owns a reference to its container (p2w_iter).
        T_ITER => p2w_release(rd(o + 8) as Value),
        T_FILE => {
            // Mirrors CPython: a file object's refcount hitting zero closes
            // it, same as relying on `__del__` as a safety net — `.close()`
            // or `with` is still the real idiom, this just means a forgotten
            // one doesn't leak the host-side handle forever.
            unsafe { p2w_host_file_close(as_handle(o as Value)) };
        }
        _ => {}
    }
    dealloc(o);
    live_dec();
}

/// Retain: increment a heap value's refcount (no-op for inline values).
#[unsafe(no_mangle)]
pub extern "C" fn p2w_retain(v: Value) {
    if is_heap(v) {
        rc_inc(v as usize);
    }
}

/// Release: decrement; free at zero (no-op for inline values).
#[unsafe(no_mangle)]
pub extern "C" fn p2w_release(v: Value) {
    if !is_heap(v) {
        return;
    }
    let o = v as usize;
    if rd(o + 4) > 1 {
        rc_dec(o);
    } else {
        free_object(o);
    }
}

// --- lists, dicts, iterators -----------------------------------------------
//
// Object tags. STR is `[tag][rc][len][bytes..]`. LIST and DICT share
// `[tag][rc][len][cap][data_off]` with a *separately allocated* backing buffer
// at `data_off`, so the object's offset (its Value) stays stable across growth
// (append/setindex never move the object). ITER is `[tag][rc][container][idx]`.
const T_LIST: u32 = 2;
const T_DICT: u32 = 3;
const T_ITER: u32 = 4;
/// A packed `list[int]`: same layout as a list, but elements are raw `i32` (not
/// boxed Values) and aren't refcounted. See VALUE_MODEL.md (Phase C).
const T_IARRAY: u32 = 7;
/// A packed `list[float]`: like `T_IARRAY` but elements are raw `f64` (8 bytes).
const T_FARRAY: u32 = 8;
/// A set: list-backed with dedup-on-insert (linear membership). Elements are
/// boxed Values, like a list, but unique. Equality is order-independent.
const T_SET: u32 = 9;
/// An immutable tuple: identical layout to a list, but a distinct tag — item
/// assignment is rejected, it prints with parentheses, and it isn't equal to a
/// list. The emitter builds a list and then `p2w_freeze`s it to this tag.
const T_TUPLE: u32 = 10;
/// A class instance: `[tag][rc][class_id][attrs]` — the class id indexes the
/// compiler-generated dispatch tables (methods are resolved by generated
/// switch functions, not here), and `attrs` is an owned `T_DICT` of
/// name → value. The runtime only knows how to construct, read/write
/// attributes, release, and ask the module for a display string
/// (`p2w_obj_repr`, generated per module).
const T_OBJECT: u32 = 11;
/// An open file: `[tag][rc][handle]` — just the host-side handle `open()`
/// got back, the same minimal shape as `T_FLOAT`'s boxed `f64`. Everything
/// else (cursor, mode, buffered writes) lives host-side — see `p2w_open`.
const T_FILE: u32 = 12;

fn coll_len(o: usize) -> usize {
    rd(o + 8) as usize
}
fn coll_cap(o: usize) -> usize {
    rd(o + 12) as usize
}
fn coll_data(o: usize) -> usize {
    rd(o + 16) as usize
}
fn set_len(o: usize, n: usize) {
    wr(o + 8, n as u32);
}

/// A fresh empty collection object of `tag` (no backing buffer yet).
fn coll_new(tag: u32) -> Value {
    let o = alloc(20);
    if o == 0 {
        stop("out of memory");
    }
    wr(o, tag);
    wr(o + 4, 1); // refcount
    live_inc();
    wr(o + 8, 0); // len
    wr(o + 12, 0); // cap
    wr(o + 16, 0); // data_off
    o as Value
}

/// Ensure the backing buffer holds at least `need` slots of `slot_bytes` each,
/// growing (and copying `used` slots) if necessary.
fn ensure_cap(o: usize, need: usize, used: usize, slot_bytes: usize) {
    let cap = coll_cap(o);
    if cap >= need {
        return;
    }
    let mut new_cap = if cap == 0 { 4 } else { cap * 2 };
    if new_cap < need {
        new_cap = need;
    }
    let new_data = alloc(new_cap * slot_bytes);
    if new_data == 0 {
        stop("out of memory");
    }
    let old_data = coll_data(o);
    for i in 0..(used * slot_bytes / 4) {
        wr(new_data + i * 4, rd(old_data + i * 4));
    }
    if cap != 0 {
        dealloc(old_data);
    }
    wr(o + 12, new_cap as u32);
    wr(o + 16, new_data as u32);
}

fn list_get(o: usize, i: usize) -> Value {
    rd(coll_data(o) + i * 4) as Value
}
fn list_set_at(o: usize, i: usize, x: Value) {
    wr(coll_data(o) + i * 4, x as u32);
}
fn list_push(o: usize, x: Value) {
    let len = coll_len(o);
    ensure_cap(o, len + 1, len, 4);
    wr(coll_data(o) + len * 4, x as u32);
    set_len(o, len + 1);
}

fn dict_key(o: usize, i: usize) -> Value {
    rd(coll_data(o) + i * 8) as Value
}
fn dict_val(o: usize, i: usize) -> Value {
    rd(coll_data(o) + i * 8 + 4) as Value
}
/// A dict key or set member can't be something that changes: a list, dict or
/// set, or a tuple holding one. Looking for one is the same TypeError, except
/// a set in a set (`finding_in_set`), which CPython allows. An instance is
/// asked for its `__hash__` when its class has one: a class with `__eq__` and
/// no `__hash__` of its own was given one that raises (src/hashing.rs).
fn must_hash(v: Value, finding_in_set: bool) -> R<()> {
    if !is_heap(v) {
        return Ok(());
    }
    match obj_tag(v) {
        T_OBJECT => {
            let _hash = Held(call_obj_op(OP_HASH, v, V_NONE)?);
        }
        T_SET if finding_in_set || is_frozen(v) => {}
        T_LIST | T_DICT | T_SET | T_IARRAY | T_FARRAY => {
            return Err(raise_type(&messages::TYPE_UNHASHABLE, type_label(v)));
        }
        T_TUPLE => {
            for i in 0..coll_len(v as usize) {
                must_hash(list_get(v as usize, i), false)?;
            }
        }
        _ => {}
    }
    Ok(())
}

fn dict_find(o: usize, key: Value) -> R<Option<usize>> {
    must_hash(key, false)?;
    find_first(coll_len(o), |i| value_eq(dict_key(o, i), key))
}
/// Remove pair `i`, handing its value to the caller.
fn dict_take(o: usize, i: usize) -> Value {
    p2w_release(dict_key(o, i)); // drop the stored key
    let v = dict_val(o, i);
    let len = coll_len(o);
    // shift the tail pairs (8 bytes each) down by one, then shrink.
    for j in i..(len - 1) {
        let src = coll_data(o) + (j + 1) * 8;
        let dst = coll_data(o) + j * 8;
        wr(dst, rd(src));
        wr(dst + 4, rd(src + 4));
    }
    set_len(o, len - 1);
    v
}

fn dict_set(o: usize, key: Value, val: Value) -> R<()> {
    // Ownership: the new key/value arrive owned (transferred in). On update we
    // keep the existing key, so release the old value and the redundant new key.
    let (key, val) = (Held(key), Held(val));
    if let Some(i) = dict_find(o, key.0)? {
        p2w_release(dict_val(o, i));
        wr(coll_data(o) + i * 8 + 4, val.give() as u32);
        return Ok(());
    }
    let len = coll_len(o);
    ensure_cap(o, len + 1, len, 8); // 8 bytes/pair
    wr(coll_data(o) + len * 8, key.give() as u32);
    wr(coll_data(o) + len * 8 + 4, val.give() as u32);
    set_len(o, len + 1);
    Ok(())
}

/// Normalize an index (negative-from-end) and bounds-check, or trap. `seq`
/// names the sequence kind in the message ("list"/"string"), matching the
/// WASM raiser's split.
/// A list or tuple index must be a whole number: `a[0, 1]` on a list of
/// lists is one tuple index, and CPython says so in these words.
fn index_must_be_int(target: Value, index: Value) -> R<()> {
    if num(index).is_none() {
        return Err(raise_named(
            &messages::TYPE_INDEX_NOT_INT,
            [
                ("seq", Fill::Word(type_label(target))),
                ("type", Fill::Word(type_label(index))),
            ],
        ));
    }
    Ok(())
}

fn norm_index(index: Value, n: i64, seq: &'static str) -> R<i64> {
    let i = match num(index) {
        Some(i) => i,
        None => {
            return Err(raise_type(
                &messages::TYPE_EXPECTED_NUMBER,
                type_label(index),
            ));
        }
    };
    let r = if i < 0 { i + n } else { i };
    if r < 0 || r >= n {
        return Err(raise_type(&messages::INDEX_OUT_OF_RANGE, seq));
    }
    Ok(r)
}

/// `a, b = v` — the element count must match the targets exactly (CPython's
/// ValueError; the WASM backend's $raise_unpack). Borrows `v`. Checked
/// before any target is bound, so a mismatch never half-assigns.
#[unsafe(no_mangle)]
pub extern "C" fn p2w_unpack_check(v: Value, n: i32) {
    let _ = try_unpack_check(v, n);
}

fn try_unpack_check(v: Value, n: i32) -> R<()> {
    demote(v); // packed -> list (see demote)
    if !(is_heap(v) && matches!(obj_tag(v), T_STR | T_LIST | T_DICT | T_SET | T_TUPLE)) {
        return Err(raise_type(&messages::TYPE_NO_LEN, type_label(v)));
    }
    if container_len(v) != n as usize {
        return Err(raise(&messages::VALUE_UNPACK_COUNT));
    }
    Ok(())
}

/// `len(v)` for any collection (string/list/dict all store len at +8).
#[unsafe(no_mangle)]
pub extern "C" fn p2w_len(v: Value) -> Value {
    or_zero(try_len(v))
}

fn try_len(v: Value) -> R<Value> {
    if is_obj(v) {
        let r = Held(call_obj_op(OP_LEN, v, V_NONE)?);
        if num(r.0).is_none() {
            return Err(raise_type(&messages::TYPE_NOT_AN_INTEGER, type_label(r.0)));
        }
        return Ok(r.give());
    }
    // len(str) is CODE POINTS (CPython's meaning) — the byte length stays
    // internal. Everything else reports its stored element count.
    if is_heap(v) && obj_tag(v) == T_STR {
        return Ok(make_int(str_cp_len(v) as i64));
    }
    if is_heap(v)
        && matches!(
            obj_tag(v),
            T_LIST | T_DICT | T_IARRAY | T_FARRAY | T_SET | T_TUPLE
        )
    {
        return Ok(make_int(coll_len(v as usize) as i64));
    }
    Err(raise_type(&messages::TYPE_NO_LEN, type_label(v)))
}

/// `target[index]` — string char, list element, or dict value.
#[unsafe(no_mangle)]
pub extern "C" fn p2w_index(target: Value, index: Value) -> Value {
    or_zero(try_index(target, index))
}

fn try_index(target: Value, index: Value) -> R<Value> {
    if is_obj(target) {
        return call_obj_op(OP_GETITEM, target, index);
    }
    if !is_heap(target) {
        return Err(raise_type(
            &messages::TYPE_NOT_SUBSCRIPTABLE,
            type_label(target),
        ));
    }
    let o = target as usize;
    Ok(match obj_tag(target) {
        T_STR => {
            // Index by CODE POINT, like CPython — a byte index handed back
            // broken pieces of any multi-byte character ('héllo'[1] was
            // the first byte of é, mojibake).
            let i = norm_index(index, str_cp_len(target) as i64, "string")?;
            str_cp_at(target, i as usize)
        }
        T_LIST | T_TUPLE => {
            index_must_be_int(target, index)?;
            let i = norm_index(index, coll_len(o) as i64, "list")?;
            owned(list_get(o, i as usize)) // hand the caller an owned ref
        }
        // Packed arrays (list[int]/list[float]) hold RAW scalars — box the
        // element into a value on read, mirroring the list arm.
        T_IARRAY => {
            let i = norm_index(index, coll_len(o) as i64, "list")?;
            make_int(list_get(o, i as usize) as i32 as i64)
        }
        T_FARRAY => {
            let i = norm_index(index, coll_len(o) as i64, "list")?;
            float_alloc(farray_get(o, i as usize))
        }
        T_DICT => match dict_find(o, index)? {
            Some(i) => owned(dict_val(o, i)),
            None => return Err(raise_key(index)),
        },
        _ => {
            return Err(raise_type(
                &messages::TYPE_NOT_SUBSCRIPTABLE,
                type_label(target),
            ));
        }
    })
}

/// `target[index] = value` — list element or dict entry.
#[unsafe(no_mangle)]
pub extern "C" fn p2w_setindex(target: Value, index: Value, value: Value) {
    let _ = try_setindex(target, index, value);
}

fn try_setindex(target: Value, index: Value, value: Value) -> R<()> {
    demote(target); // packed -> list (see demote)
    // An instance: its class's __setitem__ (key and value pass to it).
    if is_obj(target) && call_obj_setitem(target, index, value)? != 0 {
        return Ok(());
    }
    // The index and the value are ours from here.
    let (held_index, value) = (Held(index), Held(value));
    if !is_heap(target) {
        return Err(raise_type(
            &messages::TYPE_NO_ITEM_ASSIGN,
            type_label(target),
        ));
    }
    let o = target as usize;
    match obj_tag(target) {
        T_LIST => {
            index_must_be_int(target, index)?;
            let i = norm_index(index, coll_len(o) as i64, "list")?;
            p2w_release(list_get(o, i as usize)); // release the replaced element
            list_set_at(o, i as usize, value.give()); // new value transferred in
        }
        T_DICT => dict_set(o, held_index.give(), value.give())?,
        T_TUPLE => return Err(raise_type(&messages::TYPE_NO_ITEM_ASSIGN, "tuple")),
        _ => {
            return Err(raise_type(
                &messages::TYPE_NO_ITEM_ASSIGN,
                type_label(target),
            ));
        }
    }
    Ok(())
}

#[unsafe(no_mangle)]
pub extern "C" fn p2w_list_new() -> Value {
    coll_new(T_LIST)
}

#[unsafe(no_mangle)]
pub extern "C" fn p2w_tuple_new() -> Value {
    coll_new(T_TUPLE)
}

/// `list(iterable)` / `tuple(iterable)` — materialize any iterable into a fresh
/// owned list or tuple (identical shape; only the tag/display differ). Elements
/// arrive owned from `element_at`, so no extra retain.
#[unsafe(no_mangle)]
pub extern "C" fn p2w_list_of(iterable: Value) -> Value {
    or_zero(try_list_of(iterable))
}

fn try_list_of(iterable: Value) -> R<Value> {
    seq_of(iterable, T_LIST)
}

#[unsafe(no_mangle)]
pub extern "C" fn p2w_tuple_of(iterable: Value) -> Value {
    or_zero(try_tuple_of(iterable))
}

fn try_tuple_of(iterable: Value) -> R<Value> {
    seq_of(iterable, T_TUPLE)
}

fn seq_of(iterable: Value, tag: u32) -> R<Value> {
    demote(iterable); // packed -> list (see demote)
    if !(is_heap(iterable)
        && matches!(obj_tag(iterable), T_STR | T_LIST | T_DICT | T_SET | T_TUPLE))
    {
        return Err(raise_type(
            &messages::TYPE_OBJ_NOT_ITERABLE,
            type_label(iterable),
        ));
    }
    let r = Held(coll_new(tag));
    for i in 0..container_len(iterable) {
        list_push(r.0 as usize, element_at(iterable, i)?);
    }
    Ok(r.give())
}

#[unsafe(no_mangle)]
pub extern "C" fn p2w_list_append(list: Value, v: Value) -> Value {
    or_zero(try_list_append(list, v))
}

fn try_list_append(list: Value, v: Value) -> R<Value> {
    demote(list); // packed -> list (see demote)
    let v = Held(v);
    if !(is_heap(list) && obj_tag(list) == T_LIST) {
        return Err(raise_type(&messages::ATTR_NO_APPEND, type_label(list)));
    }
    list_push(list as usize, v.give());
    Ok(V_NONE)
}

/// No method `name` on this value: the end of every method lookup.
///
/// # Safety
/// `name` must point to `name_len` valid bytes.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn p2w_no_such_method(recv: Value, name: *const u8, name_len: i32) -> Value {
    or_zero(unsafe { try_no_such_method(recv, name, name_len) })
}

unsafe fn try_no_such_method(recv: Value, name: *const u8, name_len: i32) -> R<Value> {
    let name = unsafe { core::slice::from_raw_parts(name, name_len as usize) };
    Err(raise_named(
        &messages::ATTR_MISSING,
        [
            ("type", Fill::Word(type_label(recv))),
            (
                "name",
                Fill::Word(core::str::from_utf8(name).unwrap_or("?")),
            ),
        ],
    ))
}

/// The object's class has the method, but not for this many arguments.
#[unsafe(no_mangle)]
pub extern "C" fn p2w_method_arity() -> Value {
    or_zero(try_method_arity())
}

fn try_method_arity() -> R<Value> {
    Err(raise(&messages::TYPE_METHOD_ARITY))
}

/// The generated operator-dunder dispatcher's dead-end: an operator applied
/// to an instance whose class doesn't define the matching dunder (or with a
/// non-instance left operand — no `__radd__`-style reflection yet).
/// `a @ b`: instances dispatch __matmul__ / __rmatmul__ (generated glue);
/// no built-in type defines `@`.
#[unsafe(no_mangle)]
pub extern "C" fn p2w_matmul(a: Value, b: Value) -> Value {
    or_zero(try_matmul(a, b))
}

fn try_matmul(a: Value, b: Value) -> R<Value> {
    if is_obj(a) || is_obj(b) {
        return call_obj_op(OP_MATMUL, a, b);
    }
    try_matmul_unsupported(a, b)
}

/// CPython's TypeError for an `@` neither operand supports.
#[unsafe(no_mangle)]
pub extern "C" fn p2w_matmul_unsupported(a: Value, b: Value) -> Value {
    or_zero(try_matmul_unsupported(a, b))
}

fn try_matmul_unsupported(a: Value, b: Value) -> R<Value> {
    Err(raise_matmul(a, b))
}

fn raise_matmul(a: Value, b: Value) -> Raised {
    raise_error(Error {
        msg: &messages::TYPE_UNSUPPORTED_OPERAND,
        fills: [
            ("op", Fill::Word("@")),
            ("left", Fill::Word(type_label(a))),
            ("right", Fill::Word(type_label(b))),
        ],
    })
}

#[unsafe(no_mangle)]
pub extern "C" fn p2w_unsupported_numeric(a: Value, b: Value) -> Value {
    or_zero(try_unsupported_numeric(a, b))
}

fn try_unsupported_numeric(a: Value, b: Value) -> R<Value> {
    // An arithmetic operator neither operand's class handles: blame the
    // first operand that isn't a number, as the WASM helpers do.
    Err(raise_num2(a, b))
}

#[unsafe(no_mangle)]
pub extern "C" fn p2w_unsupported_operand() -> Value {
    or_zero(try_unsupported_operand())
}

fn try_unsupported_operand() -> R<Value> {
    Err(raise(&messages::TYPE_OPERANDS))
}

/// Whether `v` is a class instance — operator sites hand those to the
/// module-generated `p2w_obj_op` (dunder dispatch).
fn is_obj(v: Value) -> bool {
    is_heap(v) && obj_tag(v) == T_OBJECT
}

/// Operator codes for `p2w_obj_op` — the generated switch in
/// `src/llvm.rs::emit_class_glue` mirrors these BY HAND; keep in sync.
const OP_ADD: i32 = 0;
const OP_SUB: i32 = 1;
const OP_MUL: i32 = 2;
const OP_EQ: i32 = 3;
const OP_LT: i32 = 4;
const OP_LE: i32 = 5;
const OP_GT: i32 = 6;
const OP_GE: i32 = 7;
const OP_LEN: i32 = 8;
const OP_GETITEM: i32 = 9;
const OP_TRUEDIV: i32 = 10;
const OP_NEG: i32 = 11;
const OP_MATMUL: i32 = 12;
const OP_NE: i32 = 13;
const OP_POW: i32 = 14;
const OP_HASH: i32 = 15;

/// A fresh instance of class `class_id` with `slots` value slots and
/// `floats` float fields, all unset. Layout:
/// `[tag][rc][class_id][counts][value slot 0]…[f64 field 0]…`, where
/// `counts` packs the slot count (low 16 bits) and the float-field count
/// (high 16). A class's attributes are fixed at compile time
/// (docs/CLASS_LAYOUT.md), so each has an index; a base class's come first in
/// both areas, so an inherited attribute has the same index in every
/// subclass. An unset value slot holds 0, which no value ever is (`is_heap`
/// excludes it and every tagged value is nonzero); an unset float field
/// holds `UNSET_F64`.
#[unsafe(no_mangle)]
pub extern "C" fn p2w_obj_new(class_id: i32, slots: i32, floats: i32) -> Value {
    let n = slots.clamp(0, 0xffff) as usize;
    let nf = floats.clamp(0, 0xffff) as usize;
    let p = alloc(16 + 4 * n + 8 * nf);
    wr(p, T_OBJECT);
    wr(p + 4, 1);
    live_inc();
    wr(p + 8, class_id as u32);
    wr(p + 12, (n | (nf << 16)) as u32);
    for i in 0..n {
        wr(p + 16 + 4 * i, 0);
    }
    for i in 0..nf {
        wr_f64(p + 16 + 4 * n + 8 * i, f64::from_bits(UNSET_F64));
    }
    p as Value
}

/// The bit pattern of a float field that hasn't been set: a NaN with a
/// payload no arithmetic produces (`float("nan")` and every computed NaN are
/// 0x7ff8_0000_0000_0000). Fields are checked on read, so it never reaches
/// a program.
const UNSET_F64: u64 = 0x7ff8_dead_0000_0000;

fn rd_f64(off: usize) -> f64 {
    unsafe { core::ptr::read_unaligned(heap_base().add(off) as *const f64) }
}
fn wr_f64(off: usize, x: f64) {
    unsafe { core::ptr::write_unaligned(heap_base().add(off) as *mut f64, x) }
}

/// `obj`'s value-slot count and float-field count; traps on a non-object.
fn obj_counts(obj: Value) -> R<(usize, usize)> {
    if !(is_heap(obj) && obj_tag(obj) == T_OBJECT) {
        return Err(raise_type(&messages::ATTR_NOT_OBJECT, type_label(obj)));
    }
    let w = rd(obj as usize + 12);
    Ok(((w & 0xffff) as usize, (w >> 16) as usize))
}

/// The address of `obj`'s slot `idx`, trapping on a non-object or an index
/// past its slots (a compiler bug, never a student's).
fn slot_addr(obj: Value, idx: i32) -> R<usize> {
    let (n, _) = obj_counts(obj)?;
    if idx < 0 || idx as usize >= n {
        return Err(raise_type(&messages::ATTR_SLOT_RANGE, ""));
    }
    Ok(obj as usize + 16 + 4 * idx as usize)
}

/// The address of `obj`'s float field `f`, past its value slots.
fn fslot_addr(obj: Value, f: i32) -> R<usize> {
    let (n, nf) = obj_counts(obj)?;
    if f < 0 || f as usize >= nf {
        return Err(raise_type(&messages::ATTR_SLOT_RANGE, ""));
    }
    Ok(obj as usize + 16 + 4 * n + 8 * f as usize)
}

/// `self.x` where `x` is a float field whose index the compiler knows: the
/// raw float, nothing allocated. BORROWS `obj`. A field never set is
/// CPython's AttributeError.
#[unsafe(no_mangle)]
pub extern "C" fn p2w_fslot_get(obj: Value, f: i32) -> f64 {
    try_fslot_get(obj, f).unwrap_or(0.0)
}

fn try_fslot_get(obj: Value, f: i32) -> R<f64> {
    let x = rd_f64(fslot_addr(obj, f)?);
    if x.to_bits() == UNSET_F64 {
        return Err(raise_type(&messages::ATTR_NOT_FOUND, ""));
    }
    Ok(x)
}

/// `self.x = value` for a float field whose index the compiler knows.
#[unsafe(no_mangle)]
pub extern "C" fn p2w_fslot_set(obj: Value, f: i32, x: f64) {
    let _ = try_fslot_set(obj, f, x);
}

fn try_fslot_set(obj: Value, f: i32, x: f64) -> R<()> {
    wr_f64(fslot_addr(obj, f)?, x);
    Ok(())
}

/// `obj.x` for a float field when the object's class isn't known at compile
/// time: the raw float. An object without that field is an AttributeError.
#[unsafe(no_mangle)]
pub extern "C" fn p2w_getattr_f(obj: Value, attr_id: i32) -> f64 {
    try_getattr_f(obj, attr_id).unwrap_or(0.0)
}

fn try_getattr_f(obj: Value, attr_id: i32) -> R<f64> {
    Ok(match slot_of(obj, attr_id)? {
        idx if idx <= -2 => try_fslot_get(obj, -(idx + 2))?,
        _ => return Err(raise_type(&messages::ATTR_NOT_FOUND, "")),
    })
}

/// `obj.x = value` for a float field when the object's class isn't known.
#[unsafe(no_mangle)]
pub extern "C" fn p2w_setattr_f(obj: Value, attr_id: i32, x: f64) {
    let _ = try_setattr_f(obj, attr_id, x);
}

fn try_setattr_f(obj: Value, attr_id: i32, x: f64) -> R<()> {
    match slot_of(obj, attr_id)? {
        idx if idx <= -2 => try_fslot_set(obj, -(idx + 2), x)?,
        _ => return Err(raise_type(&messages::ATTR_NO_SLOT, "")),
    }
    Ok(())
}

/// `self.x` where the compiler knows x's slot: the value, owned (+1), or 0
/// when the slot is unset. BORROWS `obj`. An unset slot is not yet an error:
/// `self` may be an instance of a subclass that supplies `x` as a class
/// variable, so the caller falls back to `p2w_getattr`, which knows.
#[unsafe(no_mangle)]
pub extern "C" fn p2w_slot_peek(obj: Value, idx: i32) -> Value {
    or_zero(try_slot_peek(obj, idx))
}

fn try_slot_peek(obj: Value, idx: i32) -> R<Value> {
    let v = rd(slot_addr(obj, idx)?) as Value;
    Ok(if v == 0 { 0 } else { owned(v) })
}

/// `self.x = value` where the compiler knows x's slot. BORROWS `obj`,
/// TRANSFERS `value` in, and releases the value it replaces.
#[unsafe(no_mangle)]
pub extern "C" fn p2w_slot_set(obj: Value, idx: i32, value: Value) {
    let _ = try_slot_set(obj, idx, value);
}

fn try_slot_set(obj: Value, idx: i32, value: Value) -> R<()> {
    let value = Held(value);
    let a = slot_addr(obj, idx)?;
    let old = rd(a) as Value;
    wr(a, value.give() as u32);
    p2w_release(old);
    Ok(())
}

/// Where attribute `attr_id` lives in `obj`'s class: a value slot `k >= 0`,
/// float field `f` encoded as `-(f + 2)`, or -1 for none. The table is
/// generated per module (`p2w_slot_of`).
fn slot_of(obj: Value, attr_id: i32) -> R<i32> {
    if !(is_heap(obj) && obj_tag(obj) == T_OBJECT) {
        return Err(raise_type(&messages::ATTR_NOT_OBJECT, type_label(obj)));
    }
    if attr_id < 0 {
        return Ok(-1);
    }
    Ok(unsafe { p2w_slot_of(rd(obj as usize + 8) as i32, attr_id) })
}

/// `isinstance(v, <built-in type>)`, 1 or 0. `kind` is the 1-based position in
/// the compiler's `builtins::ISINSTANCE_BUILTINS`: 1 int, 2 float, 3 str,
/// 4 bool, 5 list, 6 tuple, 7 set, 8 dict, 9 frozenset. As in CPython, a bool
/// is an int, a typed list (packed int/float array) is a list, and a
/// frozenset is not a set.
#[unsafe(no_mangle)]
pub extern "C" fn p2w_isinstance_builtin(v: Value, kind: i32) -> i32 {
    let is_bool = v == V_TRUE || v == V_FALSE;
    let tag = if is_heap(v) { obj_tag(v) } else { 0 };
    let yes = match kind {
        1 => is_int(v) || is_bool,
        2 => tag == T_FLOAT,
        3 => tag == T_STR,
        4 => is_bool,
        5 => matches!(tag, T_LIST | T_IARRAY | T_FARRAY),
        6 => tag == T_TUPLE,
        7 => tag == T_SET && !is_frozen(v),
        8 => tag == T_DICT,
        9 => is_frozen(v),
        _ => false,
    };
    yes as i32
}

/// The instance's class id, or -1 when `v` isn't an object — the generated
/// method dispatchers switch on this (and fall back to the name-dispatched
/// container methods for -1).
#[unsafe(no_mangle)]
pub extern "C" fn p2w_class_id(v: Value) -> i32 {
    if is_heap(v) && obj_tag(v) == T_OBJECT {
        rd(v as usize + 8) as i32
    } else {
        -1
    }
}

/// `obj.attr` when the object's class isn't known at compile time: the
/// attribute's module-wide id finds its slot through the generated table.
/// BORROWS `obj` and `name`; returns an owned (+1) value. An unset or absent
/// slot falls back to the class variables (instance attributes shadow them),
/// which trap friendly for a method name or a true miss. `name` is only for
/// that fallback.
#[unsafe(no_mangle)]
pub extern "C" fn p2w_getattr(obj: Value, attr_id: i32, name: Value) -> Value {
    or_zero(try_getattr(obj, attr_id, name))
}

fn try_getattr(obj: Value, attr_id: i32, name: Value) -> R<Value> {
    let idx = slot_of(obj, attr_id)?;
    if idx >= 0 {
        let v = rd(slot_addr(obj, idx)?) as Value;
        if v != 0 {
            return Ok(owned(v));
        }
    } else if idx <= -2 {
        // A float field read where a boxed value is wanted (the compiler
        // reads these raw; this keeps the generic entry complete).
        let x = rd_f64(fslot_addr(obj, -(idx + 2))?);
        if x.to_bits() != UNSET_F64 {
            return Ok(float_alloc(x));
        }
    }
    call_classvar(obj, name)
}

/// Byte-compare a heap string value against a literal (for the generated
/// class-variable lookup — no allocation).
#[unsafe(no_mangle)]
/// # Safety
/// `p`/`len` must describe a valid byte literal (the compiler generates the
/// call sites from its own interned globals).
pub unsafe extern "C" fn p2w_str_eq_lit(v: Value, p: *const u8, len: i32) -> bool {
    if !(is_heap(v) && obj_tag(v) == T_STR) || str_len(v) != len as usize {
        return false;
    }
    let bytes = unsafe { core::slice::from_raw_parts(p, len as usize) };
    (0..len as usize).all(|i| str_byte(v, i) == bytes[i])
}

/// The byte pointer of a string value in linear memory — the component
/// shim's unmarshalling seam (canonical-ABI strings are `(ptr, len)` pairs;
/// see LESSON_PLAYER.md step 5e). Borrows `v`; traps on a non-string, since
/// the compiler only routes string-typed values here.
///
/// **wasm32-component only.** This truncates `heap_base() + offset` to
/// `i32`, which is lossless only because wasm32 linear memory is natively
/// ≤4GB. On a real native process (the board, or a test host) `heap_base()`
/// is an ordinary pointer-width address; truncating it here and casting
/// back to a pointer on the C side reconstructs garbage and segfaults on
/// first use. A native host capability (see `p2w_host_file_open` above)
/// must get its `(ptr, len)` from `str_as_str(v).as_ptr()`/`.len()`
/// instead — never from this function.
#[unsafe(no_mangle)]
pub extern "C" fn p2w_str_ptr(v: Value) -> i32 {
    if !(is_heap(v) && obj_tag(v) == T_STR) {
        stop("p2w_str_ptr on a non-string");
    }
    // Values are HEAP-relative offsets; the canonical ABI wants the ABSOLUTE
    // linear-memory address of the bytes.
    (heap_base() as usize + v as usize + 12) as i32
}

/// The byte length of a string value (see `p2w_str_ptr`).
#[unsafe(no_mangle)]
pub extern "C" fn p2w_str_len(v: Value) -> i32 {
    if !(is_heap(v) && obj_tag(v) == T_STR) {
        stop("p2w_str_len on a non-string");
    }
    str_len(v) as i32
}

/// The generated class-namespace lookup's dead ends.
#[unsafe(no_mangle)]
pub extern "C" fn p2w_no_such_attribute() -> Value {
    or_zero(try_no_such_attribute())
}

fn try_no_such_attribute() -> R<Value> {
    Err(raise_type(&messages::ATTR_NOT_FOUND, ""))
}

#[unsafe(no_mangle)]
pub extern "C" fn p2w_method_not_value(name: Value) -> Value {
    or_zero(try_method_not_value(name))
}

fn try_method_not_value(name: Value) -> R<Value> {
    Err(raise_text(&messages::TYPE_METHOD_AS_VALUE, name))
}

/// `obj.attr = value` when the object's class isn't known at compile time.
/// BORROWS `obj`; TRANSFERS `value` in. An object whose class has no such
/// attribute is CPython's AttributeError for a class with `__slots__`: the
/// compiler has already refused every assignment it could see was wrong.
#[unsafe(no_mangle)]
pub extern "C" fn p2w_setattr(obj: Value, attr_id: i32, value: Value) {
    let _ = try_setattr(obj, attr_id, value);
}

fn try_setattr(obj: Value, attr_id: i32, value: Value) -> R<()> {
    let held = Held(value); // the value is ours
    let idx = slot_of(obj, attr_id)?;
    if idx <= -2 {
        // A float field given a boxed number (the compiler passes these
        // raw; this keeps the generic entry complete).
        let x = try_unbox_float(value)?;
        return try_fslot_set(obj, -(idx + 2), x);
    }
    if idx < 0 {
        return Err(raise_type(&messages::ATTR_NO_SLOT, ""));
    }
    try_slot_set(obj, idx, held.give())?;
    Ok(())
}

#[unsafe(no_mangle)]
pub extern "C" fn p2w_dict_new() -> Value {
    coll_new(T_DICT)
}

/// Turn a freshly-built list into an (immutable) tuple by re-tagging it in place
/// — same layout, so no copy. The emitter builds a tuple literal as a list then
/// freezes it. A no-op on a non-list (defensive).
#[unsafe(no_mangle)]
pub extern "C" fn p2w_freeze(list: Value) -> Value {
    if is_heap(list) && obj_tag(list) == T_LIST {
        wr(list as usize, T_TUPLE);
    }
    list
}

// --- packed int arrays (list[int]) -----------------------------------------
// A T_IARRAY stores raw i32 elements (no per-element refcount), so a list of
// ints costs one heap object + a flat i32 buffer instead of boxed elements. The
// element ABI is raw `i32`, not `Value`. See VALUE_MODEL.md (Phase C).

#[unsafe(no_mangle)]
pub extern "C" fn p2w_iarray_new() -> Value {
    coll_new(T_IARRAY)
}

/// Turn a packed array into an ordinary list IN PLACE: same object, same
/// address, so every name bound to it sees the change, as in CPython.
///
/// A `list[int]` / `list[float]` the compiler can see stays packed. Once it
/// reaches code that only knows ordinary lists (an unannotated alias, a
/// method the packed path lacks, `+`, `==`, `sorted`, ...), that code calls
/// this first. The packed accessors below accept the result, so the
/// annotated name keeps working, on the slower boxed path. One way only:
/// a list is never packed again.
///
/// The buffer is rewritten in place. An int slot and a Value slot are both
/// 4 bytes; a float slot is 8, and writing Value `i` (bytes 4i..4i+4) never
/// reaches float `i + 1` (from byte 8i+8), so a forward pass is safe. The
/// capacity counts slots, so it stays valid.
fn demote(v: Value) {
    if !is_heap(v) {
        return;
    }
    let o = v as usize;
    match obj_tag(v) {
        T_IARRAY => {
            for i in 0..coll_len(o) {
                list_set_at(o, i, make_int(list_get(o, i) as i32 as i64));
            }
            wr(o, T_LIST);
        }
        T_FARRAY => {
            for i in 0..coll_len(o) {
                let x = farray_get(o, i);
                list_set_at(o, i, float_alloc(x));
            }
            wr(o, T_LIST);
        }
        _ => {}
    }
}

/// Whether `arr` is an ordinary list standing where a packed array of `tag`
/// was expected: a demoted one, or a plain `[1, 2, 3]` passed to a
/// `list[int]` parameter.
fn is_boxed_list(arr: Value) -> bool {
    is_heap(arr) && obj_tag(arr) == T_LIST
}

/// The element at `i` of a boxed list read through a `list[int]` name. The
/// annotation is not checked at run time in CPython, so an alias can have
/// put anything there; native code needs an int, so anything else stops
/// with the element's type.
fn boxed_int(arr: Value, i: usize) -> R<i32> {
    let v = list_get(arr as usize, i);
    Ok(match num(v) {
        Some(n) => n as i32,
        None => {
            return Err(raise_named(
                &messages::TYPE_PACKED_ELEMENT,
                [
                    ("ann", Fill::Word("list[int]")),
                    ("type", Fill::Word(type_label(v))),
                ],
            ));
        }
    })
}

/// Append a raw int element.
#[unsafe(no_mangle)]
pub extern "C" fn p2w_iarray_push(arr: Value, x: i32) {
    if is_boxed_list(arr) {
        list_push(arr as usize, make_int(x as i64));
        return;
    }
    if !(is_heap(arr) && obj_tag(arr) == T_IARRAY) {
        stop("expected an int array");
    }
    list_push(arr as usize, x as Value);
}

/// Bounds-checked read of a raw int element (supports Python negative indices).
#[unsafe(no_mangle)]
pub extern "C" fn p2w_iarray_get(arr: Value, idx: i32) -> i32 {
    try_iarray_get(arr, idx).unwrap_or(0)
}

fn try_iarray_get(arr: Value, idx: i32) -> R<i32> {
    let o = arr as usize;
    if is_boxed_list(arr) {
        return boxed_int(arr, checked_index(o, idx, T_LIST)?);
    }
    let i = checked_index(o, idx, T_IARRAY)?;
    Ok(list_get(o, i) as i32)
}

/// Bounds-checked write of a raw int element.
#[unsafe(no_mangle)]
pub extern "C" fn p2w_iarray_set(arr: Value, idx: i32, x: i32) {
    let _ = try_iarray_set(arr, idx, x);
}

fn try_iarray_set(arr: Value, idx: i32, x: i32) -> R<()> {
    let o = arr as usize;
    if is_boxed_list(arr) {
        let i = checked_index(o, idx, T_LIST)?;
        p2w_release(list_get(o, i));
        list_set_at(o, i, make_int(x as i64));
        return Ok(());
    }
    let i = checked_index(o, idx, T_IARRAY)?;
    list_set_at(o, i, x as Value);
    Ok(())
}

/// Normalize + bounds-check a raw index against a collection of the given tag
/// (traps on a wrong type or out-of-range index).
fn checked_index(o: usize, idx: i32, tag: u32) -> R<usize> {
    if !(is_heap(o as Value) && obj_tag(o as Value) == tag) {
        stop("expected an array");
    }
    let n = coll_len(o) as i64;
    let i = if (idx as i64) < 0 {
        idx as i64 + n
    } else {
        idx as i64
    };
    if i < 0 || i >= n {
        return Err(raise_type(&messages::INDEX_OUT_OF_RANGE, "list"));
    }
    Ok(i as usize)
}

// --- packed float arrays (list[float]) -------------------------------------
// Like T_IARRAY but each element is a raw f64 (8-byte slots).

fn farray_get(o: usize, i: usize) -> f64 {
    unsafe { core::ptr::read_unaligned(heap_base().add(coll_data(o) + i * 8) as *const f64) }
}
fn farray_set_at(o: usize, i: usize, x: f64) {
    unsafe { core::ptr::write_unaligned(heap_base().add(coll_data(o) + i * 8) as *mut f64, x) };
}
fn farray_push(o: usize, x: f64) {
    let len = coll_len(o);
    ensure_cap(o, len + 1, len, 8);
    farray_set_at(o, len, x);
    set_len(o, len + 1);
}

#[unsafe(no_mangle)]
pub extern "C" fn p2w_farray_new() -> Value {
    coll_new(T_FARRAY)
}

#[unsafe(no_mangle)]
pub extern "C" fn p2w_farray_push(arr: Value, x: f64) {
    if is_boxed_list(arr) {
        list_push(arr as usize, float_alloc(x));
        return;
    }
    if !(is_heap(arr) && obj_tag(arr) == T_FARRAY) {
        stop("expected a float array");
    }
    farray_push(arr as usize, x);
}

#[unsafe(no_mangle)]
pub extern "C" fn p2w_farray_get(arr: Value, idx: i32) -> f64 {
    try_farray_get(arr, idx).unwrap_or(0.0)
}

fn try_farray_get(arr: Value, idx: i32) -> R<f64> {
    let o = arr as usize;
    if is_boxed_list(arr) {
        // As a packed list[float] already does, an int element reads as
        // its float value.
        let v = list_get(o, checked_index(o, idx, T_LIST)?);
        if is_float(v) {
            return Ok(as_f64(v));
        }
        return Ok(match num(v) {
            Some(n) => n as f64,
            None => {
                return Err(raise_named(
                    &messages::TYPE_PACKED_ELEMENT,
                    [
                        ("ann", Fill::Word("list[float]")),
                        ("type", Fill::Word(type_label(v))),
                    ],
                ));
            }
        });
    }
    let i = checked_index(o, idx, T_FARRAY)?;
    Ok(farray_get(o, i))
}

#[unsafe(no_mangle)]
pub extern "C" fn p2w_farray_set(arr: Value, idx: i32, x: f64) {
    let _ = try_farray_set(arr, idx, x);
}

fn try_farray_set(arr: Value, idx: i32, x: f64) -> R<()> {
    let o = arr as usize;
    if is_boxed_list(arr) {
        let i = checked_index(o, idx, T_LIST)?;
        p2w_release(list_get(o, i));
        list_set_at(o, i, float_alloc(x));
        return Ok(());
    }
    let i = checked_index(o, idx, T_FARRAY)?;
    farray_set_at(o, i, x);
    Ok(())
}

// --- sets ------------------------------------------------------------------
// A set reuses the list storage but keeps elements unique. Membership and the
// set operators (& | ^ -) are linear scans — fine for the small sets a teaching
// program builds. Set equality (in value_eq) is order-independent.

/// Whether the set/list at offset `o` already contains an element equal to `v`.
fn coll_contains(o: usize, v: Value) -> R<bool> {
    Ok(find_first(coll_len(o), |i| value_eq(list_get(o, i), v))?.is_some())
}

#[unsafe(no_mangle)]
pub extern "C" fn p2w_set_new() -> Value {
    coll_new(T_SET)
}

/// `set(iterable)` — a new set of the iterable's (deduplicated) elements.
/// Borrows the iterable; the set takes its own (retained) refs.
#[unsafe(no_mangle)]
pub extern "C" fn p2w_set_of(iterable: Value) -> Value {
    or_zero(try_set_of(iterable))
}

fn try_set_of(iterable: Value) -> R<Value> {
    demote(iterable); // packed -> list (see demote)
    if !(is_heap(iterable)
        && matches!(obj_tag(iterable), T_STR | T_LIST | T_DICT | T_SET | T_TUPLE))
    {
        return Err(raise_type(&messages::TYPE_NO_LEN, type_label(iterable)));
    }
    let r = Held(p2w_set_new());
    for i in 0..container_len(iterable) {
        // element_at returns an owned element; set_add transfers it (or releases
        // it as a duplicate).
        try_set_add(r.0, element_at(iterable, i)?)?;
    }
    Ok(r.give())
}

/// `abs(x)` — |int| or |float|, matching the WAT `$py_abs`.
#[unsafe(no_mangle)]
pub extern "C" fn p2w_abs(v: Value) -> Value {
    or_zero(try_abs(v))
}

fn try_abs(v: Value) -> R<Value> {
    if is_float(v) {
        return Ok(float_alloc(libm::fabs(as_f64(v))));
    }
    Ok(match num(v) {
        Some(n) => make_int(if n < 0 { -n } else { n }),
        None => return Err(raise_type(&messages::TYPE_EXPECTED_NUMBER, type_label(v))),
    })
}

/// `round(x)` — nearest integer, ties to even (CPython's rule; `rint` == the
/// WAT `f64.nearest`). `round(x, n)` rounds to n decimals and stays a float.
#[unsafe(no_mangle)]
pub extern "C" fn p2w_round1(v: Value) -> Value {
    or_zero(try_round1(v))
}

fn try_round1(v: Value) -> R<Value> {
    Ok(match fnum(v) {
        Some(x) => make_int(float_to_int(libm::rint(x))?),
        None => return Err(raise_type(&messages::TYPE_EXPECTED_NUMBER, type_label(v))),
    })
}

#[unsafe(no_mangle)]
pub extern "C" fn p2w_round2(v: Value, ndigits: Value) -> Value {
    or_zero(try_round2(v, ndigits))
}

fn try_round2(v: Value, ndigits: Value) -> R<Value> {
    let x = match fnum(v) {
        Some(x) => x,
        None => return Err(raise_type(&messages::TYPE_EXPECTED_NUMBER, type_label(v))),
    };
    let n = num(ndigits).unwrap_or(0);
    Ok(match decimal::round(x, n) {
        Ok(r) => float_alloc(r),
        Err(()) => return Err(raise(&messages::ROUND_OVERFLOW)),
    })
}

/// `sum(iterable)`: the items added up, starting from 0.
#[unsafe(no_mangle)]
pub extern "C" fn p2w_sum(iterable: Value) -> Value {
    or_zero(try_sum(iterable, make_int(0)))
}

/// `sum(iterable, start)`. `start` stays the caller's.
#[unsafe(no_mangle)]
pub extern "C" fn p2w_sum_from(iterable: Value, start: Value) -> Value {
    or_zero(try_sum(iterable, start))
}

/// Adding floats one after another loses a little at each step, and the
/// little bits add up: ten 0.1s come to 0.9999999999999999. CPython (3.12 on)
/// keeps what each step lost in a second number and adds it back at the end,
/// and so does this, step for step, so the last digit agrees.
///
/// Only a float added to a float is tracked. An int is added plainly, as
/// CPython does it, and what was lost so far is kept for the end.
fn try_sum(iterable: Value, start: Value) -> R<Value> {
    demote(iterable); // packed -> list (see demote)
    if !(is_heap(iterable)
        && matches!(obj_tag(iterable), T_STR | T_LIST | T_DICT | T_SET | T_TUPLE))
    {
        return Err(raise_type(&messages::TYPE_NO_LEN, type_label(iterable)));
    }
    if fnum(start).is_none() {
        return Err(raise_type(
            &messages::TYPE_EXPECTED_NUMBER,
            type_label(start),
        ));
    }
    p2w_retain(start);
    let mut acc = Held(start);
    let mut lost = 0.0f64;
    for i in 0..container_len(iterable) {
        let el = Held(element_at(iterable, i)?);
        if is_float(acc.0) && is_float(el.0) {
            let (total, x) = (as_f64(acc.0), as_f64(el.0));
            let (next, more) = sum_step(total, x);
            lost += more;
            acc = Held(float_alloc(next));
            continue;
        }
        if is_float(acc.0) && num(el.0).is_none() {
            // Not a number: `+` will say so, or an object's own method will
            // answer. Either way it starts from the corrected total.
            acc = Held(float_alloc(sum_end(as_f64(acc.0), lost)));
            lost = 0.0;
        }
        acc = Held(try_add(acc.0, el.0)?);
    }
    if is_float(acc.0) && lost != 0.0 {
        acc = Held(float_alloc(sum_end(as_f64(acc.0), lost)));
    }
    Ok(acc.give())
}

/// One step of a float sum: the new total, and what rounding dropped from it.
/// The larger of the two numbers is the one whose low digits survive, so the
/// loss is worked out from that side.
fn sum_step(total: f64, x: f64) -> (f64, f64) {
    let next = total + x;
    let lost = if total.abs() >= x.abs() {
        (total - next) + x
    } else {
        (x - next) + total
    };
    (next, lost)
}

/// The total with what was lost put back. Once the total has reached
/// infinity the loss is not a number, and is left out.
fn sum_end(total: f64, lost: f64) -> f64 {
    if lost != 0.0 && lost.is_finite() {
        total + lost
    } else {
        total
    }
}

/// Two lists, or two tuples: `<` `<=` `>` `>=` order them item by item.
fn same_seq(a: Value, b: Value) -> bool {
    demote(a);
    demote(b); // packed -> list (see demote)
    is_heap(a) && is_heap(b) && obj_tag(a) == obj_tag(b) && matches!(obj_tag(a), T_LIST | T_TUPLE)
}

/// `a OP b` for two lists or two tuples, `op` 2 `<`, 3 `<=`, 4 `>`, 5 `>=`:
/// the first pair of items that isn't equal decides, by the same operator
/// (so it may be an instance's own, or fail as that operator does); if one
/// runs out first, the lengths decide. BORROWS both.
fn seq_cmp(a: Value, b: Value, op: i32) -> R<bool> {
    let (oa, ob) = (a as usize, b as usize);
    let (na, nb) = (coll_len(oa), coll_len(ob));
    for i in 0..na.min(nb) {
        let (x, y) = (list_get(oa, i), list_get(ob, i));
        if !value_eq(x, y)? {
            let answer = Held(match op {
                2 => try_lt(x, y)?,
                3 => try_le(x, y)?,
                4 => try_gt(x, y)?,
                _ => try_ge(x, y)?,
            });
            return Ok(p2w_truthy(answer.0));
        }
    }
    Ok(match op {
        2 => na < nb,
        3 => na <= nb,
        4 => na > nb,
        _ => na >= nb,
    })
}

fn both_strs(a: Value, b: Value) -> bool {
    is_heap(a) && obj_tag(a) == T_STR && is_heap(b) && obj_tag(b) == T_STR
}

/// `a < b` for `min`/`max` and native `sorted`: lexicographic for two
/// strings, else numeric — the same ordering as the WAT `$sort_lt`.
fn value_lt(a: Value, b: Value) -> R<bool> {
    if both_strs(a, b) {
        return Ok(str_lt(a, b));
    }
    if same_seq(a, b) {
        return seq_cmp(a, b, 2);
    }
    Ok(match (fnum(a), fnum(b)) {
        (Some(x), Some(y)) => x < y,
        _ => return Err(raise_num2(a, b)),
    })
}

/// `min(iterable)` / `max(iterable)` — the winning ORIGINAL element (so
/// `min(1, 2.0)` is the int 1). Empty is an error, like CPython. The winner is
/// returned owned; losers are released as we go.
#[unsafe(no_mangle)]
pub extern "C" fn p2w_min(iterable: Value) -> Value {
    or_zero(try_min(iterable))
}

fn try_min(iterable: Value) -> R<Value> {
    min_max(iterable, true)
}

#[unsafe(no_mangle)]
pub extern "C" fn p2w_max(iterable: Value) -> Value {
    or_zero(try_max(iterable))
}

fn try_max(iterable: Value) -> R<Value> {
    min_max(iterable, false)
}

fn min_max(iterable: Value, want_min: bool) -> R<Value> {
    demote(iterable); // packed -> list (see demote)
    if !(is_heap(iterable)
        && matches!(obj_tag(iterable), T_STR | T_LIST | T_DICT | T_SET | T_TUPLE))
    {
        return Err(raise_type(&messages::TYPE_NO_LEN, type_label(iterable)));
    }
    let n = container_len(iterable);
    if n == 0 {
        return Err(raise(&messages::VALUE_EMPTY_SEQUENCE));
    }
    let mut acc = Held(element_at(iterable, 0)?);
    for i in 1..n {
        let el = Held(element_at(iterable, i)?);
        let take = if want_min {
            value_lt(el.0, acc.0)?
        } else {
            value_lt(acc.0, el.0)?
        };
        if take {
            acc = el;
        }
    }
    Ok(acc.give())
}

/// `float(x)` — int/bool widen, float copies, a numeric string is parsed by
/// `core`'s correctly-rounded decimal-to-float (matches CPython / strtod, so
/// the differential oracle agrees bit-for-bit). Borrows `v`.
#[unsafe(no_mangle)]
pub extern "C" fn p2w_float_of(v: Value) -> Value {
    or_zero(try_float_of(v))
}

fn try_float_of(v: Value) -> R<Value> {
    if is_float(v) {
        return Ok(float_alloc(as_f64(v)));
    }
    if is_int(v) {
        return Ok(float_alloc(as_int(v) as f64));
    }
    if v == V_TRUE {
        return Ok(float_alloc(1.0));
    }
    if v == V_FALSE {
        return Ok(float_alloc(0.0));
    }
    if is_heap(v) && obj_tag(v) == T_STR {
        match parse_float_str(v) {
            Some(x) => return Ok(float_alloc(x)),
            None => return Err(raise_text(&messages::VALUE_FLOAT_PARSE, v)),
        }
    }
    // An instance converts through its class's __float__ (CPython: the
    // result must be a float, else TypeError).
    if is_heap(v) && obj_tag(v) == T_OBJECT {
        let held = Held(call_obj_float(v)?);
        let r = held.0;
        if r != 0 {
            if is_float(r) {
                return Ok(held.give());
            }
            return Err(raise_type(
                &messages::TYPE_FLOAT_RETURNED_NON_FLOAT,
                type_label(r),
            ));
        }
    }
    Err(raise_type(&messages::TYPE_EXPECTED_NUMBER, type_label(v)))
}

/// Parse a decimal float from a string value using `core`'s correctly-rounded
/// `dec2flt`, so the result is bit-identical to CPython/`strtod` on every input
/// (a hand-rolled `mantissa * 10^k` reader drifts by an ULP on values like
/// `123.456` or `1e-10`). Values are arena OFFSETS, so `heap_base()` maps `v`
/// to the real address of its (contiguous ASCII) bytes — no copy, no length cap.
fn parse_float_str(v: Value) -> Option<f64> {
    let len = str_len(v);
    let bytes = unsafe { core::slice::from_raw_parts(heap_base().add(v as usize + 12), len) };
    let s = core::str::from_utf8(bytes).ok()?.trim();
    if !s.contains('_') {
        return s.parse::<f64>().ok();
    }
    // CPython allows one underscore between two digits (`1_000.5`). Copy the
    // text without them into a stack buffer; anything longer isn't a number
    // a student types.
    let b = s.as_bytes();
    let mut buf = [0u8; 64];
    let mut n = 0;
    for (i, &c) in b.iter().enumerate() {
        if c == b'_' {
            let digit = |j: Option<usize>| j.and_then(|j| b.get(j)).is_some_and(u8::is_ascii_digit);
            if !digit(i.checked_sub(1)) || !digit(Some(i + 1)) {
                return None;
            }
        } else {
            *buf.get_mut(n)? = c;
            n += 1;
        }
    }
    core::str::from_utf8(&buf[..n]).ok()?.parse::<f64>().ok()
}

/// A fresh 2-tuple owning `a` and `b` (both transferred in) — the element shape
/// `enumerate`/`zip` yield.
fn pair(a: Value, b: Value) -> Value {
    let t = coll_new(T_TUPLE);
    list_push(t as usize, a);
    list_push(t as usize, b);
    t
}

/// `range(start, end, step)` materialized as a list (the value form; the
/// for-statement uses a raw counted loop). A zero step yields an empty list
/// rather than looping forever. Mirrors the WAT `$range_list`.
#[unsafe(no_mangle)]
pub extern "C" fn p2w_range_list(start: i32, end: i32, step: i32) -> Value {
    let out = coll_new(T_LIST);
    if step != 0 {
        let (end, step) = (end as i64, step as i64);
        let mut i = start as i64; // i64 so the increment can't wrap mid-loop
        loop {
            let done = if step > 0 { i >= end } else { i <= end };
            if done {
                break;
            }
            list_push(out as usize, make_int(i));
            i += step;
        }
    }
    out
}

/// `enumerate(iterable, start)` — a list of `(index, element)` tuples.
#[unsafe(no_mangle)]
pub extern "C" fn p2w_enumerate(iterable: Value, start: i32) -> Value {
    or_zero(try_enumerate(iterable, start))
}

fn try_enumerate(iterable: Value, start: i32) -> R<Value> {
    demote(iterable); // packed -> list (see demote)
    if !(is_heap(iterable)
        && matches!(obj_tag(iterable), T_STR | T_LIST | T_DICT | T_SET | T_TUPLE))
    {
        return Err(raise_type(&messages::TYPE_NO_LEN, type_label(iterable)));
    }
    let out = Held(coll_new(T_LIST));
    for i in 0..container_len(iterable) {
        let item = element_at(iterable, i)?;
        let idx = make_int(start as i64 + i as i64);
        list_push(out.0 as usize, pair(idx, item));
    }
    Ok(out.give())
}

/// `zip(a, b)` — a list of `(a_i, b_i)` tuples, truncated to the shorter input.
#[unsafe(no_mangle)]
pub extern "C" fn p2w_zip2(a: Value, b: Value) -> Value {
    or_zero(try_zip2(a, b))
}

fn try_zip2(a: Value, b: Value) -> R<Value> {
    demote(a);
    demote(b); // packed -> list (see demote)
    for v in [a, b] {
        if !(is_heap(v) && matches!(obj_tag(v), T_STR | T_LIST | T_DICT | T_SET | T_TUPLE)) {
            return Err(raise_type(&messages::TYPE_NO_LEN, type_label(v)));
        }
    }
    let (la, lb) = (container_len(a), container_len(b));
    let n = if la < lb { la } else { lb };
    let out = Held(coll_new(T_LIST));
    for i in 0..n {
        let x = Held(element_at(a, i)?);
        let y = element_at(b, i)?;
        list_push(out.0 as usize, pair(x.give(), y));
    }
    Ok(out.give())
}

/// `sorted(iterable, reverse)` — a new list, stable insertion sort using
/// `value_lt` (lexicographic strings, else numeric). Matches the WAT
/// `$py_sorted`. Elements are owned copies; `reverse` is borrowed.
#[unsafe(no_mangle)]
pub extern "C" fn p2w_sorted(iterable: Value, reverse: Value) -> Value {
    or_zero(try_sorted(iterable, reverse))
}

fn try_sorted(iterable: Value, reverse: Value) -> R<Value> {
    demote(iterable); // packed -> list (see demote)
    if !(is_heap(iterable)
        && matches!(obj_tag(iterable), T_STR | T_LIST | T_DICT | T_SET | T_TUPLE))
    {
        return Err(raise_type(&messages::TYPE_NO_LEN, type_label(iterable)));
    }
    let rev = p2w_truthy(reverse);
    let out = Held(coll_new(T_LIST));
    let o = out.0 as usize;
    let n = container_len(iterable);
    for i in 0..n {
        list_push(o, element_at(iterable, i)?);
    }
    sort_items(o, rev, |v| v)?;
    Ok(out.give())
}

/// Insertion sort in place over a list of already-built pairs (each pair
/// itself a 2-element list `[key, original_elem]`), comparing by each
/// pair's element 0 — the generic half of `sorted(xs, key=...)`'s
/// decorate-sort-undecorate. It never calls the Python key function
/// itself; the caller (`llvm.rs`'s call-site codegen, which alone knows
/// the resolved function's exact signature) has already built every pair
/// before calling this. `pairs` and `reverse` are internal plumbing, not
/// user-supplied values, so unlike `p2w_sorted` this has no input to
/// validate.
#[unsafe(no_mangle)]
pub extern "C" fn p2w_sorted_by_key(pairs: Value, reverse: Value) -> Value {
    or_zero(try_sorted_by_key(pairs, reverse))
}

fn try_sorted_by_key(pairs: Value, reverse: Value) -> R<Value> {
    // A pair's key, borrowed from it: the pair outlives the sort.
    sort_items(pairs as usize, p2w_truthy(reverse), |p| {
        list_get(p as usize, 0)
    })?;
    Ok(pairs)
}

/// Add `v` (transferred); a duplicate is dropped (its ref released).
#[unsafe(no_mangle)]
pub extern "C" fn p2w_set_add(set: Value, v: Value) {
    let _ = try_set_add(set, v);
}

fn try_set_add(set: Value, v: Value) -> R<()> {
    if !(is_heap(set) && obj_tag(set) == T_SET) {
        stop("expected a set");
    }
    let v = Held(v);
    must_hash(v.0, false)?;
    if coll_contains(set as usize, v.0)? {
        // redundant: the set already owns an equal element
    } else {
        list_push(set as usize, v.give());
    }
    Ok(())
}

/// `value in container` — membership for sets/lists (by equality), dict keys, and
/// substrings. Returns a boxed bool.
#[unsafe(no_mangle)]
pub extern "C" fn p2w_in(value: Value, container: Value) -> Value {
    or_zero(try_in(value, container))
}

fn try_in(value: Value, container: Value) -> R<Value> {
    demote(container); // packed -> list (see demote)
    if !is_heap(container) {
        return Err(raise_type(
            &messages::TYPE_ARG_NOT_ITERABLE,
            type_label(container),
        ));
    }
    let o = container as usize;
    let found = match obj_tag(container) {
        T_SET => {
            must_hash(value, true)?;
            coll_contains(o, value)?
        }
        T_LIST | T_TUPLE => coll_contains(o, value)?,
        T_DICT => dict_find(o, value)?.is_some(),
        T_STR => str_contains(container, value)?,
        _ => {
            return Err(raise_type(
                &messages::TYPE_ARG_NOT_ITERABLE,
                type_label(container),
            ));
        }
    };
    Ok(make_bool(found))
}

/// `value not in container`.
#[unsafe(no_mangle)]
pub extern "C" fn p2w_notin(value: Value, container: Value) -> Value {
    or_zero(try_notin(value, container))
}

fn try_notin(value: Value, container: Value) -> R<Value> {
    Ok(make_bool(!p2w_truthy(try_in(value, container)?)))
}

/// New set of the elements common to both (intersection, `a & b`).
fn set_intersect(a: usize, b: usize) -> R<Value> {
    let r = Held(set_like(a));
    for i in 0..coll_len(a) {
        let e = list_get(a, i);
        if coll_contains(b, e)? {
            list_push(r.0 as usize, owned(e));
        }
    }
    Ok(r.give())
}

/// New set of all elements from either (union, `a | b`).
fn set_union(a: usize, b: usize) -> R<Value> {
    let r = Held(set_like(a));
    for i in 0..coll_len(a) {
        list_push(r.0 as usize, owned(list_get(a, i)));
    }
    for i in 0..coll_len(b) {
        let e = list_get(b, i);
        if !coll_contains(r.0 as usize, e)? {
            list_push(r.0 as usize, owned(e));
        }
    }
    Ok(r.give())
}

/// New set of elements in exactly one (symmetric difference, `a ^ b`).
fn set_symdiff(a: usize, b: usize) -> R<Value> {
    let r = Held(set_like(a));
    for i in 0..coll_len(a) {
        let e = list_get(a, i);
        if !coll_contains(b, e)? {
            list_push(r.0 as usize, owned(e));
        }
    }
    for i in 0..coll_len(b) {
        let e = list_get(b, i);
        if !coll_contains(a, e)? {
            list_push(r.0 as usize, owned(e));
        }
    }
    Ok(r.give())
}

/// New set of elements in `a` but not `b` (difference, `a - b`).
fn set_difference(a: usize, b: usize) -> R<Value> {
    let r = Held(set_like(a));
    for i in 0..coll_len(a) {
        let e = list_get(a, i);
        if !coll_contains(b, e)? {
            list_push(r.0 as usize, owned(e));
        }
    }
    Ok(r.give())
}

fn both_sets(a: Value, b: Value) -> bool {
    is_heap(a) && obj_tag(a) == T_SET && is_heap(b) && obj_tag(b) == T_SET
}

/// Remove the element equal to `v` from the set at `o` (releasing it and shifting
/// the tail down). Returns whether it was present. Does not touch `v` itself.
/// A set method's argument as a set: `s.union([1, 2])` takes anything a loop
/// does, as in CPython. Takes ownership of `v`, returns an owned set.
fn as_set(v: Value) -> R<Value> {
    if is_heap(v) && obj_tag(v) == T_SET {
        return Ok(v);
    }
    let v = Held(v);
    let items = Held(try_as_seq(v.0)?); // an iterator's or instance's items
    try_set_of(items.0)
}

fn set_remove(o: usize, v: Value) -> R<bool> {
    must_hash(v, true)?;
    let n = coll_len(o);
    for i in 0..n {
        if value_eq(list_get(o, i), v)? {
            p2w_release(list_get(o, i)); // the set owned this element
            for j in i..(n - 1) {
                list_set_at(o, j, list_get(o, j + 1));
            }
            set_len(o, n - 1);
            return Ok(true);
        }
    }
    Ok(false)
}

/// Whether every element of set `a` is in set `b` (a ⊆ b).
fn set_subset(a: usize, b: usize) -> R<bool> {
    all(coll_len(a), |i| coll_contains(b, list_get(a, i)))
}

/// Whether the string `needle` occurs in the string `hay` (naive search).
fn str_contains(hay: Value, needle: Value) -> R<bool> {
    if !(is_heap(needle) && obj_tag(needle) == T_STR) {
        return Err(raise_type(
            &messages::TYPE_IN_STRING_LEFT,
            type_label(needle),
        ));
    }
    let (hl, nl) = (str_len(hay), str_len(needle));
    if nl == 0 {
        return Ok(true);
    }
    if nl > hl {
        return Ok(false);
    }
    Ok((0..=(hl - nl))
        .any(|start| (0..nl).all(|j| str_byte(hay, start + j) == str_byte(needle, j))))
}

/// `a & b` — set intersection, or integer bitwise-and.
#[unsafe(no_mangle)]
pub extern "C" fn p2w_band(a: Value, b: Value) -> Value {
    or_zero(try_band(a, b))
}

fn try_band(a: Value, b: Value) -> R<Value> {
    if both_sets(a, b) {
        return set_intersect(a as usize, b as usize);
    }
    Ok(match (num(a), num(b)) {
        (Some(x), Some(y)) => make_int(x & y),
        _ => return Err(raise_num2(a, b)),
    })
}

/// `a | b` — set union, dict merge, or integer bitwise-or.
#[unsafe(no_mangle)]
pub extern "C" fn p2w_bor(a: Value, b: Value) -> Value {
    or_zero(try_bor(a, b))
}

fn try_bor(a: Value, b: Value) -> R<Value> {
    if both_sets(a, b) {
        return set_union(a as usize, b as usize);
    }
    if is_heap(a) && is_heap(b) && obj_tag(a) == T_DICT && obj_tag(b) == T_DICT {
        return dict_merge(a as usize, b as usize);
    }
    Ok(match (num(a), num(b)) {
        (Some(x), Some(y)) => make_int(x | y),
        _ => return Err(raise_num2(a, b)),
    })
}

/// `a ^ b` — set symmetric difference, or integer bitwise-xor.
#[unsafe(no_mangle)]
pub extern "C" fn p2w_bxor(a: Value, b: Value) -> Value {
    or_zero(try_bxor(a, b))
}

fn try_bxor(a: Value, b: Value) -> R<Value> {
    if both_sets(a, b) {
        return set_symdiff(a as usize, b as usize);
    }
    Ok(match (num(a), num(b)) {
        (Some(x), Some(y)) => make_int(x ^ y),
        _ => return Err(raise_num2(a, b)),
    })
}

/// `a << b` — integer left shift. Past 32 bits it is an overflow, as in any
/// other whole-number arithmetic. Ints only.
#[unsafe(no_mangle)]
pub extern "C" fn p2w_shl(a: Value, b: Value) -> Value {
    or_zero(try_shl(a, b))
}

fn try_shl(a: Value, b: Value) -> R<Value> {
    Ok(match (num(a), num(b)) {
        (Some(_), Some(n)) if n < 0 => return Err(raise(&messages::SHIFT_NEGATIVE)),
        (Some(0), Some(_)) => make_int(0),
        (Some(x), Some(n)) => {
            if n > 31 || i32::try_from(x << n).is_err() {
                p2w_overflow();
            }
            make_int(x << n)
        }
        _ => return Err(raise_num2(a, b)),
    })
}

/// `a >> b` — integer arithmetic (sign-preserving) right shift. Shifting by 31
/// or more leaves only the sign. Ints only.
#[unsafe(no_mangle)]
pub extern "C" fn p2w_shr(a: Value, b: Value) -> Value {
    or_zero(try_shr(a, b))
}

fn try_shr(a: Value, b: Value) -> R<Value> {
    Ok(match (num(a), num(b)) {
        (Some(_), Some(n)) if n < 0 => return Err(raise(&messages::SHIFT_NEGATIVE)),
        (Some(x), Some(n)) => make_int(x >> n.min(31)),
        _ => return Err(raise_num2(a, b)),
    })
}

/// `~a` — bitwise inversion (`~x == -x - 1`). Ints only.
#[unsafe(no_mangle)]
pub extern "C" fn p2w_invert(a: Value) -> Value {
    or_zero(try_invert(a))
}

fn try_invert(a: Value) -> R<Value> {
    Ok(match num(a) {
        Some(x) => make_int(!x),
        None => return Err(raise_type(&messages::TYPE_EXPECTED_NUMBER, type_label(a))),
    })
}

// --- iteration protocol ----------------------------------------------------

/// The byte width of a UTF-8 sequence from its lead byte.
fn utf8_width(b: u8) -> usize {
    if b < 0x80 {
        1
    } else if b & 0xE0 == 0xC0 {
        2
    } else if b & 0xF0 == 0xE0 {
        3
    } else {
        4
    }
}

/// CODE POINTS in a string — what Python's len(str) means. Strings are
/// stored UTF-8, so this counts non-continuation bytes; the raw byte length
/// (`str_len`/`coll_len`) stays the internal unit for string algorithms.
fn str_cp_len(v: Value) -> usize {
    let n = str_len(v);
    let mut k = 0;
    for i in 0..n {
        if str_byte(v, i) & 0xC0 != 0x80 {
            k += 1;
        }
    }
    k
}

/// The `k`-th code point of a string, as a fresh one-character string.
/// Bounds are the caller's job (checked against `str_cp_len`).
fn str_cp_at(v: Value, k: usize) -> Value {
    let n = str_len(v);
    let mut i = 0;
    let mut seen = 0;
    while i < n {
        let w = utf8_width(str_byte(v, i)).min(n - i);
        if seen == k {
            let mut buf = [0u8; 4];
            for (j, slot) in buf.iter_mut().enumerate().take(w) {
                *slot = str_byte(v, i + j);
            }
            return str_alloc(&buf[..w]);
        }
        seen += 1;
        i += w;
    }
    str_alloc(&[])
}

/// Number of elements a for-each yields over `c` — code points for a
/// string (CPython's meaning), stored length for everything else.
fn container_len(c: Value) -> usize {
    if obj_tag(c) == T_STR {
        return str_cp_len(c);
    }
    coll_len(c as usize)
}

/// The element at position `i` of a for-each over `c` (list element, string
/// CHARACTER — a whole code point, not a byte — dict key, or set member).
fn element_at(c: Value, i: usize) -> R<Value> {
    Ok(match obj_tag(c) {
        T_STR => str_cp_at(c, i), // freshly allocated -> already owned
        T_LIST | T_SET | T_TUPLE => owned(list_get(c as usize, i)),
        T_DICT => owned(dict_key(c as usize, i)),
        _ => return Err(raise_type(&messages::TYPE_OBJ_NOT_ITERABLE, type_label(c))),
    })
}

/// `iter(c)`, and what a for loop walks. An iterator is its own iterator
/// (so a loop consumes it, and after a `break` `next()` goes on from there,
/// as in CPython); an instance gives what its __iter__ returns, which must
/// be an iterator. What could only end by an exception p2w can't catch yet
/// (an instance with __next__, ended by StopIteration, or __getitem__
/// alone, ended by IndexError) is refused with that reason. Returns an
/// owned iterator.
#[unsafe(no_mangle)]
pub extern "C" fn p2w_iter(c: Value) -> Value {
    or_zero(try_iter(c))
}

fn try_iter(c: Value) -> R<Value> {
    demote(c); // packed -> list (see demote)
    if is_heap(c) && obj_tag(c) == T_ITER {
        p2w_retain(c);
        return Ok(c);
    }
    if is_obj(c) {
        return iter_of_instance(c);
    }
    if !(is_heap(c) && matches!(obj_tag(c), T_STR | T_LIST | T_DICT | T_SET | T_TUPLE)) {
        return Err(raise_type(&messages::TYPE_FOR_NOT_ITERABLE, type_label(c)));
    }
    let o = alloc(16);
    if o == 0 {
        stop("out of memory");
    }
    wr(o, T_ITER);
    wr(o + 4, 1);
    live_inc();
    // The iterator OWNS a reference to its container: `iter([1, 2])` may
    // outlive the list it was made from (freed with the iterator, below).
    p2w_retain(c);
    wr(o + 8, c as u32); // container
    wr(o + 12, 0); // index
    Ok(o as Value)
}

fn iter_of_instance(c: Value) -> R<Value> {
    let has = |op: i32, v: Value| -> R<bool> { Ok(call_obj_iterop(op, v)? != 0) };
    if !has(4, c)? {
        if has(2, c)? || has(3, c)? {
            return Err(raise_type(&messages::ITER_NEEDS_EXCEPTIONS, type_label(c)));
        }
        return Err(raise_type(&messages::TYPE_OBJ_NOT_ITERABLE, type_label(c)));
    }
    let held = Held(call_obj_iterop(0, c)?);
    let r = held.0;
    if is_heap(r) && obj_tag(r) == T_ITER {
        return Ok(held.give());
    }
    if is_obj(r) && has(2, r)? {
        return Err(raise_type(&messages::ITER_NEEDS_EXCEPTIONS, type_label(c)));
    }
    Err(raise_type(&messages::TYPE_ITER_NON_ITERATOR, type_label(r)))
}

/// `next(it)` / `next(it, default)`: the iterator's next item, else the
/// default, else StopIteration. An instance runs its own __next__ (one call
/// needs no exception). BORROWS both; returns an owned value.
#[unsafe(no_mangle)]
pub extern "C" fn p2w_next(it: Value, dflt: Value, has_default: i32) -> Value {
    or_zero(try_next(it, dflt, has_default))
}

fn try_next(it: Value, dflt: Value, has_default: i32) -> R<Value> {
    if is_heap(it) && obj_tag(it) == T_ITER {
        if p2w_iter_has(it) {
            return try_iter_next(it);
        }
        if has_default != 0 {
            p2w_retain(dflt);
            return Ok(dflt);
        }
        return Err(raise(&messages::STOP_ITERATION));
    }
    if is_obj(it) && call_obj_iterop(2, it)? != 0 {
        return call_obj_iterop(1, it);
    }
    Err(raise_type(&messages::TYPE_NOT_AN_ITERATOR, type_label(it)))
}

/// What a builtin that takes an iterable (list, sum, sorted, ...) walks: an
/// iterator's or instance's items as a fresh list (an iterator is used up,
/// as consuming it in CPython leaves it); anything else as it is. BORROWS
/// `x`; returns an owned value.
#[unsafe(no_mangle)]
pub extern "C" fn p2w_as_seq(x: Value) -> Value {
    or_zero(try_as_seq(x))
}

fn try_as_seq(x: Value) -> R<Value> {
    let it = Held(if is_obj(x) || (is_heap(x) && obj_tag(x) == T_ITER) {
        try_iter(x)?
    } else {
        p2w_retain(x);
        return Ok(x);
    });
    let l = Held(p2w_list_new());
    while p2w_iter_has(it.0) {
        list_push(l.0 as usize, try_iter_next(it.0)?); // owned element -> the list
    }
    Ok(l.give())
}

/// `any(seq)` / `all(seq)` over a container (the compiler hands an iterator
/// or instance over as a list first): the truth of the items, stopping at
/// the first that decides it. BORROWS `seq`.
#[unsafe(no_mangle)]
pub extern "C" fn p2w_any(seq: Value) -> Value {
    or_zero(try_any(seq))
}

fn try_any(seq: Value) -> R<Value> {
    any_all(seq, true)
}
#[unsafe(no_mangle)]
pub extern "C" fn p2w_all(seq: Value) -> Value {
    or_zero(try_all(seq))
}

fn try_all(seq: Value) -> R<Value> {
    any_all(seq, false)
}
fn any_all(seq: Value, want: bool) -> R<Value> {
    let it = Held(try_iter(seq)?);
    let mut found = !want;
    while p2w_iter_has(it.0) {
        let v = try_iter_next(it.0)?;
        let t = p2w_truthy(v);
        p2w_release(v);
        if t == want {
            found = want;
            break;
        }
    }
    Ok(make_bool(found))
}

/// The name CPython gives an iterator over this container.
fn iter_type_name(it: Value) -> &'static str {
    let c = rd(it as usize + 8) as Value;
    match obj_tag(c) {
        T_TUPLE => "tuple_iterator",
        T_STR => "str_ascii_iterator",
        T_DICT => "dict_keyiterator",
        T_SET => "set_iterator",
        _ => "list_iterator",
    }
}

#[unsafe(no_mangle)]
pub extern "C" fn p2w_iter_has(it: Value) -> bool {
    let o = it as usize;
    let c = rd(o + 8) as Value;
    (rd(o + 12) as usize) < container_len(c)
}

#[unsafe(no_mangle)]
pub extern "C" fn p2w_iter_next(it: Value) -> Value {
    or_zero(try_iter_next(it))
}

fn try_iter_next(it: Value) -> R<Value> {
    let o = it as usize;
    let c = rd(o + 8) as Value;
    let i = rd(o + 12) as usize;
    wr(o + 12, (i + 1) as u32);
    element_at(c, i)
}

// --- method dispatch (by name, on the receiver's type) ---------------------

/// True if the (ptr,len) method name equals `expected`.
///
/// # Safety
/// `ptr` must point to `len` valid bytes.
unsafe fn name_eq(ptr: *const u8, len: i32, expected: &[u8]) -> bool {
    len as usize == expected.len()
        && unsafe { core::slice::from_raw_parts(ptr, len as usize) } == expected
}

/// `recv.method()` — 0-argument methods (e.g. list `pop`).
///
/// # Safety
/// `name` must point to `name_len` valid bytes.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn p2w_method0(recv: Value, name: *const u8, name_len: i32) -> Value {
    or_zero(unsafe { try_method0(recv, name, name_len) })
}

unsafe fn try_method0(recv: Value, name: *const u8, name_len: i32) -> R<Value> {
    demote(recv); // packed -> list (see demote)
    if is_heap(recv) && obj_tag(recv) == T_LIST {
        let o = recv as usize;
        if unsafe { name_eq(name, name_len, b"pop") } {
            let len = coll_len(o);
            if len == 0 {
                return Err(raise(&messages::INDEX_POP_EMPTY));
            }
            let v = list_get(o, len - 1);
            set_len(o, len - 1);
            return Ok(v);
        }
        if unsafe { name_eq(name, name_len, b"sort") } {
            list_sort_inplace(o)?;
            return Ok(V_NONE);
        }
        // `xs.clear()` — empty the list in place (every other name for it
        // sees the change), releasing each element.
        if unsafe { name_eq(name, name_len, b"clear") } {
            for i in 0..coll_len(o) {
                p2w_release(list_get(o, i));
            }
            set_len(o, 0);
            return Ok(V_NONE);
        }
        if unsafe { name_eq(name, name_len, b"reverse") } {
            list_reverse_inplace(o);
            return Ok(V_NONE);
        }
    }
    if is_heap(recv) && obj_tag(recv) == T_DICT {
        let o = recv as usize;
        if unsafe { name_eq(name, name_len, b"clear") } {
            dict_clear_impl(o);
            return Ok(V_NONE);
        }
        if unsafe { name_eq(name, name_len, b"keys") } {
            return Ok(dict_view_impl(recv, 0));
        }
        if unsafe { name_eq(name, name_len, b"values") } {
            return Ok(dict_view_impl(recv, 1));
        }
        if unsafe { name_eq(name, name_len, b"items") } {
            return Ok(dict_view_impl(recv, 2));
        }
    }
    if is_frozen(recv) {
        if unsafe { name_eq(name, name_len, b"copy") } {
            p2w_retain(recv); // it can't change, so it is its own copy
            return Ok(recv);
        }
        if unsafe { name_eq(name, name_len, b"clear") || name_eq(name, name_len, b"pop") } {
            return Ok(unsafe { try_no_such_method(recv, name, name_len)? });
        }
    }
    if is_heap(recv) && obj_tag(recv) == T_SET {
        let o = recv as usize;
        if unsafe { name_eq(name, name_len, b"clear") } {
            for i in 0..coll_len(o) {
                p2w_release(list_get(o, i));
            }
            set_len(o, 0);
            return Ok(V_NONE);
        }
        if unsafe { name_eq(name, name_len, b"copy") } {
            return try_set_of(recv); // fresh set, elements retained
        }
        if unsafe { name_eq(name, name_len, b"pop") } {
            let len = coll_len(o);
            if len == 0 {
                return Err(raise(&messages::KEY_POP_EMPTY_SET));
            }
            let v = list_get(o, len - 1); // arbitrary element, transferred out
            set_len(o, len - 1);
            return Ok(v);
        }
    }
    if is_heap(recv) && unsafe { name_eq(name, name_len, b"copy") } {
        match obj_tag(recv) {
            T_LIST => return try_list_of(recv),
            T_SET => return try_set_of(recv),
            _ => {}
        }
    }
    if is_float(recv) && unsafe { name_eq(name, name_len, b"is_integer") } {
        let x = as_f64(recv);
        return Ok(make_bool(x.is_finite() && libm::trunc(x) == x));
    }
    // `n.bit_count()`: the ones in the binary form of abs(n). A bool is an
    // int here, as in Python.
    if unsafe { name_eq(name, name_len, b"bit_count") } {
        if is_int(recv) {
            return Ok(make_int(as_int(recv).unsigned_abs().count_ones() as i64));
        }
        if recv == V_TRUE || recv == V_FALSE {
            return Ok(make_int((recv == V_TRUE) as i64));
        }
    }
    if is_heap(recv) && obj_tag(recv) == T_STR {
        if unsafe { name_eq(name, name_len, b"upper") } {
            return Ok(str_case_shift(recv, true));
        }
        if unsafe { name_eq(name, name_len, b"lower") } {
            return Ok(str_case_shift(recv, false));
        }
        if unsafe { name_eq(name, name_len, b"strip") } {
            return Ok(str_strip(recv, true, true));
        }
        if unsafe { name_eq(name, name_len, b"lstrip") } {
            return Ok(str_strip(recv, true, false));
        }
        if unsafe { name_eq(name, name_len, b"rstrip") } {
            return Ok(str_strip(recv, false, true));
        }
        if unsafe { name_eq(name, name_len, b"capitalize") } {
            return Ok(str_capitalize(recv));
        }
        if unsafe { name_eq(name, name_len, b"title") } {
            return Ok(str_title(recv));
        }
        if unsafe { name_eq(name, name_len, b"split") } {
            return str_split(recv, None);
        }
        if unsafe { name_eq(name, name_len, b"isdigit") } {
            return Ok(str_is_class(recv, |c| (48..=57).contains(&c)));
        }
        if unsafe { name_eq(name, name_len, b"isalpha") } {
            return Ok(str_is_class(recv, |c| {
                (65..=90).contains(&c) || (97..=122).contains(&c)
            }));
        }
    }
    if is_heap(recv) && obj_tag(recv) == T_FILE {
        let handle = as_handle(recv);
        if unsafe { name_eq(name, name_len, b"readline") } {
            return Ok(unsafe { p2w_host_file_readline(handle) });
        }
        if unsafe { name_eq(name, name_len, b"read") } {
            return Ok(unsafe { p2w_host_file_read(handle) });
        }
        if unsafe { name_eq(name, name_len, b"close") } {
            unsafe { p2w_host_file_close(handle) };
            return Ok(V_NONE);
        }
        if unsafe { name_eq(name, name_len, b"__enter__") } {
            return Ok(owned(recv)); // the SAME file object, same reason `with` works on any class
        }
    }
    Ok(unsafe { try_no_such_method(recv, name, name_len)? })
}

/// `recv.method(a)` — 1-argument methods (e.g. list `append`, `pop(i)`).
///
/// # Safety
/// `name` must point to `name_len` valid bytes.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn p2w_method1(
    recv: Value,
    name: *const u8,
    name_len: i32,
    a: Value,
) -> Value {
    or_zero(unsafe { try_method1(recv, name, name_len, a) })
}

unsafe fn try_method1(recv: Value, name: *const u8, name_len: i32, a: Value) -> R<Value> {
    demote(recv);
    demote(a); // packed -> list (see demote)
    let held = Held(a); // the argument is ours
    if is_heap(recv) && obj_tag(recv) == T_FILE && unsafe { name_eq(name, name_len, b"write") } {
        if !(is_heap(a) && obj_tag(a) == T_STR) {
            return Err(raise_file_text("what write() is given", a));
        }
        let handle = as_handle(recv);
        let text = str_as_str(a);
        unsafe { p2w_host_file_write(handle, text.as_ptr(), text.len() as i32) };
        // write() returns the character count, matching CPython (and this
        // project's own debug interpreter) — CODE POINTS, not bytes, same
        // as `len()`.
        let n = str_cp_len(a) as i64;
        return Ok(make_int(n));
    }
    if is_heap(recv) && obj_tag(recv) == T_STR {
        if unsafe { name_eq(name, name_len, b"split") } {
            // `a` may be `None` (an explicit `s.split(None)`, same shape as
            // omitting it) or a string separator.
            let r = if a == V_NONE {
                str_split(recv, None)?
            } else {
                str_split(recv, Some(a))?
            };
            return Ok(r);
        }
        if unsafe { name_eq(name, name_len, b"join") } {
            let items = Held(try_as_seq(a)?); // an iterator's or instance's items
            let r = str_join(recv, items.0)?;
            return Ok(r);
        }
        if unsafe { name_eq(name, name_len, b"find") } {
            let r = make_int(str_find_idx(recv, a));
            return Ok(r);
        }
        if unsafe { name_eq(name, name_len, b"startswith") } {
            let r = str_starts_ends(recv, a, true);
            return Ok(r);
        }
        if unsafe { name_eq(name, name_len, b"endswith") } {
            let r = str_starts_ends(recv, a, false);
            return Ok(r);
        }
        if unsafe { name_eq(name, name_len, b"zfill") } {
            let w = as_int(a).max(0) as usize;
            return Ok(str_zfill(recv, w));
        }
        for (m, l, r) in [
            (&b"strip"[..], true, true),
            (b"lstrip", true, false),
            (b"rstrip", false, true),
        ] {
            if unsafe { name_eq(name, name_len, m) } {
                let out = str_strip_chars(recv, a, l, r)?;
                return Ok(out);
            }
        }
        for (m, kind) in [(&b"ljust"[..], 0), (b"rjust", 1), (b"center", 2)] {
            if unsafe { name_eq(name, name_len, m) } {
                let out = str_just(recv, a, V_NONE, kind)?;
                return Ok(out);
            }
        }
    }
    // `count`/`index` apply to strings AND list/tuple (structural-equality
    // search), matching `$py_count`/`$py_index_of`'s shared dispatch.
    if is_heap(recv) && matches!(obj_tag(recv), T_STR | T_LIST | T_TUPLE) {
        if unsafe { name_eq(name, name_len, b"count") } {
            let r = py_count(recv, a)?;
            return Ok(r);
        }
        if unsafe { name_eq(name, name_len, b"index") } {
            let r = py_index_of(recv, a)?;
            return Ok(r);
        }
    }
    if is_heap(recv) && obj_tag(recv) == T_LIST {
        if unsafe { name_eq(name, name_len, b"append") } {
            list_push(recv as usize, held.give());
            return Ok(V_NONE);
        }
        if unsafe { name_eq(name, name_len, b"pop") } {
            let o = recv as usize;
            let n = coll_len(o) as i64;
            // CPython checks emptiness before the index: `[].pop(5)` is
            // "pop from empty list", not an index error.
            if n == 0 {
                return Err(raise(&messages::INDEX_POP_EMPTY));
            }
            let k = match num(a) {
                Some(k) => k,
                None => return Err(raise_type(&messages::TYPE_EXPECTED_NUMBER, type_label(a))),
            };
            let r = if k < 0 { k + n } else { k };
            if r < 0 || r >= n {
                return Err(raise(&messages::INDEX_POP_RANGE));
            }
            let i = r as usize;
            let v = list_get(o, i);
            // shift the tail down by one
            for j in i..(coll_len(o) - 1) {
                list_set_at(o, j, list_get(o, j + 1));
            }
            set_len(o, coll_len(o) - 1);
            return Ok(v);
        }
        if unsafe { name_eq(name, name_len, b"extend") } {
            list_extend_impl(recv, a)?;
            return Ok(V_NONE);
        }
        // `xs.remove(x)` — drop the first element equal to x (by ==, so
        // `[1, 2].remove(2.0)` finds the 2), or ValueError.
        if unsafe { name_eq(name, name_len, b"remove") } {
            let o = recv as usize;
            let Some(i) = find_first(coll_len(o), |i| value_eq(list_get(o, i), a))? else {
                return Err(raise(&messages::VALUE_LIST_REMOVE));
            };
            p2w_release(list_get(o, i));
            for j in i..(coll_len(o) - 1) {
                list_set_at(o, j, list_get(o, j + 1));
            }
            set_len(o, coll_len(o) - 1);
            return Ok(V_NONE);
        }
    }
    // `d.pop(key)` — remove the pair and hand its value out (owned). Backs
    // `del d[key]`, which desugars to a discarded pop. Missing key traps, like
    // CPython's KeyError (the subset has no exceptions to catch it).
    // `d.get(key)` — the value, or None when absent. The key was transferred
    // to us: release it after the lookup.
    if is_heap(recv) && obj_tag(recv) == T_DICT && unsafe { name_eq(name, name_len, b"get") } {
        let o = recv as usize;
        let r = match dict_find(o, a)? {
            Some(i) => owned(dict_val(o, i)),
            None => V_NONE,
        };
        return Ok(r);
    }
    if is_heap(recv) && obj_tag(recv) == T_DICT && unsafe { name_eq(name, name_len, b"update") } {
        dict_update_impl(recv, a)?;
        return Ok(V_NONE);
    }
    // `d.setdefault(key)` — the 1-arg form; default is implicitly `None`,
    // the same split `dict.get` uses between `p2w_method1`/`p2w_method2`.
    if is_heap(recv) && obj_tag(recv) == T_DICT && unsafe { name_eq(name, name_len, b"setdefault") }
    {
        return dict_setdefault_impl(recv, held.give(), V_NONE);
    }
    if is_heap(recv) && obj_tag(recv) == T_DICT && unsafe { name_eq(name, name_len, b"pop") } {
        let o = recv as usize;
        let Some(i) = dict_find(o, a)? else {
            return Err(raise_key(a));
        };
        let v = dict_take(o, i);
        return Ok(v);
    }
    // Set methods. The argument `a` is transferred to us; `add` stores it (or
    // releases a duplicate), the rest read it and release it before returning.
    if is_frozen(recv) {
        for m in [
            &b"add"[..],
            b"discard",
            b"remove",
            b"update",
            b"intersection_update",
            b"difference_update",
            b"symmetric_difference_update",
        ] {
            if unsafe { name_eq(name, name_len, m) } {
                return Ok(unsafe { try_no_such_method(recv, name, name_len)? });
            }
        }
    }
    if is_heap(recv) && obj_tag(recv) == T_SET {
        let o = recv as usize;
        if unsafe { name_eq(name, name_len, b"add") } {
            try_set_add(recv, held.give())?;
            return Ok(V_NONE);
        }
        if unsafe { name_eq(name, name_len, b"discard") } {
            set_remove(o, a)?;
            return Ok(V_NONE);
        }
        if unsafe { name_eq(name, name_len, b"remove") } {
            must_hash(a, true)?;
            if !coll_contains(o, a)? {
                return Err(raise_key(a));
            }
            set_remove(o, a)?;
            return Ok(V_NONE);
        }
        // other-set operations: new set, then release the argument.
        let op: Option<fn(usize, usize) -> R<Value>> =
            if unsafe { name_eq(name, name_len, b"union") } {
                Some(set_union)
            } else if unsafe { name_eq(name, name_len, b"intersection") } {
                Some(set_intersect)
            } else if unsafe { name_eq(name, name_len, b"difference") } {
                Some(set_difference)
            } else if unsafe { name_eq(name, name_len, b"symmetric_difference") } {
                Some(set_symdiff)
            } else {
                None
            };
        if let Some(f) = op {
            let a = Held(as_set(held.give())?);
            let r = f(o, a.0 as usize)?;
            return Ok(r);
        }
        // The in-place forms: the same operation, and the set takes the
        // result's contents, as `|=` does.
        let op: Option<fn(usize, usize) -> R<Value>> =
            if unsafe { name_eq(name, name_len, b"update") } {
                Some(set_union)
            } else if unsafe { name_eq(name, name_len, b"intersection_update") } {
                Some(set_intersect)
            } else if unsafe { name_eq(name, name_len, b"difference_update") } {
                Some(set_difference)
            } else if unsafe { name_eq(name, name_len, b"symmetric_difference_update") } {
                Some(set_symdiff)
            } else {
                None
            };
        if let Some(f) = op {
            let a = Held(as_set(held.give())?);
            let r = f(o, a.0 as usize)?;
            p2w_release(p2w_inplace(recv, r));
            return Ok(V_NONE);
        }
        if unsafe { name_eq(name, name_len, b"isdisjoint") } {
            let a = Held(as_set(held.give())?);
            let common = Held(set_intersect(o, a.0 as usize)?);
            return Ok(make_bool(coll_len(common.0 as usize) == 0));
        }
        if unsafe { name_eq(name, name_len, b"issubset") } {
            let a = Held(as_set(held.give())?);
            let r = make_bool(set_subset(o, a.0 as usize)?);
            return Ok(r);
        }
        if unsafe { name_eq(name, name_len, b"issuperset") } {
            let a = Held(as_set(held.give())?);
            let r = make_bool(set_subset(a.0 as usize, o)?);
            return Ok(r);
        }
    }
    Ok(unsafe { try_no_such_method(recv, name, name_len)? })
}

/// `recv.method(a, b)` — 2-argument methods (`dict.get`'s default form,
/// `str.replace`).
///
/// # Safety
/// `name` must point to `name_len` valid bytes.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn p2w_method2(
    recv: Value,
    name: *const u8,
    name_len: i32,
    a: Value,
    b: Value,
) -> Value {
    or_zero(unsafe { try_method2(recv, name, name_len, a, b) })
}

unsafe fn try_method2(recv: Value, name: *const u8, name_len: i32, a: Value, b: Value) -> R<Value> {
    demote(recv);
    demote(a);
    demote(b); // packed -> list (see demote)
    let (held_a, held_b) = (Held(a), Held(b)); // the arguments are ours
    // The set methods CPython lets take several arguments take one here.
    if is_heap(recv) && obj_tag(recv) == T_SET {
        for m in [
            &b"union"[..],
            b"intersection",
            b"difference",
            b"update",
            b"intersection_update",
            b"difference_update",
        ] {
            if unsafe { name_eq(name, name_len, m) } {
                return Err(raise(&messages::TYPE_SET_ONE_ARGUMENT));
            }
        }
    }
    if is_heap(recv) && obj_tag(recv) == T_STR && unsafe { name_eq(name, name_len, b"replace") } {
        let r = str_replace(recv, a, b);
        return Ok(r);
    }
    if is_heap(recv) && obj_tag(recv) == T_STR {
        for (m, kind) in [(&b"ljust"[..], 0), (b"rjust", 1), (b"center", 2)] {
            if unsafe { name_eq(name, name_len, m) } {
                let out = str_just(recv, a, b, kind)?;
                return Ok(out);
            }
        }
    }
    if is_heap(recv) && obj_tag(recv) == T_LIST && unsafe { name_eq(name, name_len, b"insert") } {
        let Some(idx) = num(a) else {
            return Err(raise_type(&messages::TYPE_NOT_AN_INTEGER, type_label(a)));
        };
        list_insert_impl(recv as usize, idx, held_b.give()); // `b` is stored, not released
        return Ok(V_NONE);
    }
    // `d.get(key, default)` — CPython's idiom for a lookup that can't raise
    // (the thing to teach before exceptions). Both args were transferred:
    // the key is released after the lookup; the default is handed back
    // (still owned) when the key is absent, released when it was found.
    if is_heap(recv) && obj_tag(recv) == T_DICT && unsafe { name_eq(name, name_len, b"get") } {
        let o = recv as usize;
        let r = match dict_find(o, a)? {
            Some(i) => owned(dict_val(o, i)),
            None => held_b.give(),
        };
        return Ok(r);
    }
    if is_heap(recv) && obj_tag(recv) == T_DICT && unsafe { name_eq(name, name_len, b"setdefault") }
    {
        return dict_setdefault_impl(recv, held_a.give(), held_b.give());
    }
    // `d.pop(key, default)`: the default, still owned, when there is no key.
    if is_heap(recv) && obj_tag(recv) == T_DICT && unsafe { name_eq(name, name_len, b"pop") } {
        let o = recv as usize;
        let r = match dict_find(o, a)? {
            Some(i) => dict_take(o, i),
            None => held_b.give(),
        };
        return Ok(r);
    }
    Ok(unsafe { try_no_such_method(recv, name, name_len)? })
}

// --- printing --------------------------------------------------------------

/// Write a value's `str()` form via the byte sink `out` (no trailing newline).
/// Generic so the formatting logic is testable without the device's putc.
fn write_value(v: Value, out: &mut impl FnMut(u8)) -> R<()> {
    if is_int(v) {
        write_int(as_int(v), out);
        return Ok(());
    } else if is_float(v) {
        write_float(as_f64(v), out);
        return Ok(());
    } else if v == V_TRUE {
        return {
            write_bytes(b"True", out);
            Ok(())
        };
    } else if v == V_FALSE {
        return {
            write_bytes(b"False", out);
            Ok(())
        };
    } else if v == V_NONE {
        return {
            write_bytes(b"None", out);
            Ok(())
        };
    }
    if !is_heap(v) {
        return {
            write_bytes(b"<object>", out);
            Ok(())
        };
    }
    let o = v as usize;
    match obj_tag(v) {
        T_STR => {
            // print() shows a string bare (no quotes), like Python str().
            for i in 0..str_len(v) {
                out(str_byte(v, i));
            }
        }
        T_LIST => {
            out(b'[');
            for i in 0..coll_len(o) {
                if i > 0 {
                    write_bytes(b", ", out);
                }
                write_repr(list_get(o, i), out)?;
            }
            out(b']');
        }
        T_TUPLE => {
            let n = coll_len(o);
            out(b'(');
            for i in 0..n {
                if i > 0 {
                    write_bytes(b", ", out);
                }
                write_repr(list_get(o, i), out)?;
            }
            if n == 1 {
                out(b','); // a 1-tuple keeps its trailing comma: (5,)
            }
            out(b')');
        }
        T_DICT => {
            out(b'{');
            for i in 0..coll_len(o) {
                if i > 0 {
                    write_bytes(b", ", out);
                }
                write_repr(dict_key(o, i), out)?;
                write_bytes(b": ", out);
                write_repr(dict_val(o, i), out)?;
            }
            out(b'}');
        }
        T_SET => {
            // Sorted canonical display when homogeneously orderable (all
            // numeric or all strings) — browser-backend parity; mixed sets
            // fall back to insertion order. Selection-print keeps it
            // no_std + zero-allocation (set elements are unique, so a
            // strictly-greater-than-last scan visits each exactly once).
            let n = coll_len(o);
            // A frozenset shows as `frozenset({...})`, or `frozenset()`.
            let frozen = is_frozen(v);
            if frozen {
                write_bytes(b"frozenset(", out);
            }
            if n == 0 {
                // `{}` is an empty dict; CPython shows an empty set as set().
                write_bytes(if frozen { &b")"[..] } else { b"set()" }, out);
                return Ok(());
            }
            out(b'{');
            let all_num = (0..n).all(|i| {
                let e = list_get(o, i);
                num(e).is_some() || is_float(e)
            });
            let all_str = (0..n).all(|i| {
                let e = list_get(o, i);
                is_heap(e) && obj_tag(e) == T_STR
            });
            if n > 1 && (all_num || all_str) {
                let key = |v: Value| -> f64 {
                    if let Some(k) = num(v) {
                        k as f64
                    } else {
                        as_f64(v)
                    }
                };
                let lt = |a: Value, b: Value| -> bool {
                    if all_num {
                        key(a) < key(b)
                    } else {
                        str_lt(a, b)
                    }
                };
                let mut last: Value = 0;
                for printed in 0..n {
                    let mut best: Option<Value> = None;
                    for i in 0..n {
                        let e = list_get(o, i);
                        if printed > 0 && !lt(last, e) {
                            continue;
                        }
                        best = match best {
                            Some(b2) if !lt(e, b2) => Some(b2),
                            _ => Some(e),
                        };
                    }
                    let e = best.expect("selection scan always finds the next element");
                    if printed > 0 {
                        write_bytes(b", ", out);
                    }
                    write_repr(e, out)?;
                    last = e;
                }
            } else {
                for i in 0..n {
                    if i > 0 {
                        write_bytes(b", ", out);
                    }
                    write_repr(list_get(o, i), out)?;
                }
            }
            out(b'}');
            if frozen {
                out(b')');
            }
        }
        T_IARRAY => {
            // A packed int array prints like a list; elements are raw ints.
            out(b'[');
            for i in 0..coll_len(o) {
                if i > 0 {
                    write_bytes(b", ", out);
                }
                write_int(list_get(o, i) as i32 as i64, out);
            }
            out(b']');
        }
        T_FARRAY => {
            out(b'[');
            for i in 0..coll_len(o) {
                if i > 0 {
                    write_bytes(b", ", out);
                }
                write_float(farray_get(o, i), out);
            }
            out(b']');
        }
        T_OBJECT => {
            // The module knows the class names and __str__/__repr__ methods;
            // ask it (generated switch), print the returned string, drop it.
            let s = call_obj_repr(v)?;
            for i in 0..str_len(s) {
                out(str_byte(s, i));
            }
            p2w_release(s);
        }
        // `<list_iterator object>` (CPython adds an address no program can
        // rely on).
        T_ITER => {
            write_bytes(b"<", out);
            write_bytes(iter_type_name(v).as_bytes(), out);
            write_bytes(b" object>", out);
        }
        _ => write_bytes(b"<object>", out),
    }
    Ok(())
}

/// Like `write_value`, but strings are quoted (the `repr()` form used *inside*
/// containers, matching Python).
fn write_repr(v: Value, out: &mut impl FnMut(u8)) -> R<()> {
    if is_heap(v) && obj_tag(v) == T_STR {
        out(b'\'');
        for i in 0..str_len(v) {
            out(str_byte(v, i));
        }
        out(b'\'');
    } else if is_heap(v) && obj_tag(v) == T_OBJECT {
        // An instance's repr is its __repr__ (CPython; not __str__).
        let s = call_obj_repr_r(v)?;
        for i in 0..str_len(s) {
            out(str_byte(s, i));
        }
        p2w_release(s);
    } else {
        write_value(v, out)?;
    }
    Ok(())
}

fn write_bytes(b: &[u8], out: &mut impl FnMut(u8)) {
    for &c in b {
        out(c);
    }
}

/// Decimal formatting of an integer with no allocation (`no_std`-friendly).
fn write_int(n: i64, out: &mut impl FnMut(u8)) {
    if n < 0 {
        out(b'-');
    }
    // Work in the non-positive domain so i64::MIN doesn't overflow on negate.
    let mut neg = if n < 0 { n } else { n.wrapping_neg() };
    let mut buf = [0u8; 20];
    let mut i = buf.len();
    loop {
        i -= 1;
        buf[i] = b'0' + (-(neg % 10)) as u8;
        neg /= 10;
        if neg == 0 {
            break;
        }
    }
    write_bytes(&buf[i..], out);
}

/// Decimal of an unsigned integer (used for a float's integer part).
fn write_u64(mut n: u64, out: &mut impl FnMut(u8)) {
    let mut buf = [0u8; 20];
    let mut i = buf.len();
    loop {
        i -= 1;
        buf[i] = b'0' + (n % 10) as u8;
        n /= 10;
        if n == 0 {
            break;
        }
    }
    write_bytes(&buf[i..], out);
}

/// Format an `f64` exactly as CPython's `repr`/`str`: the shortest string that
/// round-trips (via `ryu`, round-half-to-even) laid out with CPython's rules —
/// scientific notation when `decpt <= -4 || decpt > 16`, a trailing `.0` on
/// whole numbers, a two-digit padded exponent. Mirrors `rust_p2w::py_float_repr`
/// (the WASM host + debugger use that; a cross-check test keeps them in step).
fn write_float(x: f64, out: &mut impl FnMut(u8)) {
    if x.is_nan() {
        return write_bytes(b"nan", out);
    }
    if x.is_sign_negative() {
        out(b'-'); // also catches -0.0, like CPython
    }
    let mag = x.abs();
    if mag.is_infinite() {
        return write_bytes(b"inf", out);
    }
    let mut buf = ryu::Buffer::new();
    let s = buf.format_finite(mag); // shortest digits; e.g. "1.5", "0.0001", "1e-10"

    // Split any exponent, then the mantissa's integer/fraction digits.
    let (mant, exp) = match s.split_once(['e', 'E']) {
        Some((m, e)) => (m, e.parse::<i32>().unwrap_or(0)),
        None => (s, 0),
    };
    let (int_str, frac_str) = match mant.split_once('.') {
        Some((i, f)) => (i, f),
        None => (mant, ""),
    };
    // Concatenate the digits (ryu's shortest form is short — 24 bytes is ample).
    let mut all = [0u8; 32];
    let mut len = 0;
    for b in int_str.bytes().chain(frac_str.bytes()) {
        all[len] = b;
        len += 1;
    }
    let point = int_str.len() as i32;

    let mut first = 0;
    while first < len && all[first] == b'0' {
        first += 1;
    }
    if first == len {
        return write_bytes(b"0.0", out); // zero (sign already emitted for -0.0)
    }
    let mut last = len - 1;
    while all[last] == b'0' {
        last -= 1;
    }
    let digits = &all[first..=last];
    let n = digits.len() as i32;
    let decpt = point - first as i32 + exp;

    if decpt <= -4 || decpt > 16 {
        out(digits[0]);
        if digits.len() > 1 {
            out(b'.');
            write_bytes(&digits[1..], out);
        }
        out(b'e');
        let e = decpt - 1;
        out(if e < 0 { b'-' } else { b'+' });
        let ea = e.unsigned_abs() as u64;
        if ea < 10 {
            out(b'0');
        }
        write_u64(ea, out);
    } else if decpt <= 0 {
        write_bytes(b"0.", out);
        for _ in 0..(-decpt) {
            out(b'0');
        }
        write_bytes(digits, out);
    } else if decpt >= n {
        write_bytes(digits, out);
        for _ in 0..(decpt - n) {
            out(b'0');
        }
        write_bytes(b".0", out);
    } else {
        let k = decpt as usize;
        write_bytes(&digits[..k], out);
        out(b'.');
        write_bytes(&digits[k..], out);
    }
}

unsafe extern "C" {
    /// The platform byte sink: USB-CDC on the device. (Provided at final link;
    /// host tests supply a stub — see the tests module.)
    fn p2w_putc(c: u8);
    /// The per-run random seed (fixed 42 in the run oracle, per-attempt on a
    /// real host) — same contract as the WASM backend's `env.seed`.
    fn p2w_host_seed() -> i32;
    /// The platform byte source (stdin / USB-CDC): next byte, or a negative
    /// value at end-of-input. (Provided at final link, like `p2w_putc`.)
    fn p2w_getc() -> i32;
    /// The display string for a class instance — GENERATED per module by the
    /// compiler (a switch over class ids calling `__str__`/`__repr__` or
    /// building the default `<Name object>`). Returns an owned heap string.
    fn p2w_obj_repr(v: Value) -> Value;
    /// `float(instance)` through its class's `__float__` — GENERATED per
    /// module. BORROWS `v`; returns the method's owned result, or 0 when
    /// the class has no `__float__`.
    fn p2w_obj_float(v: Value) -> Value;
    /// `repr()` of an instance — GENERATED per module: `__repr__` if the
    /// class defines one, else `<Name object>`. Returns an owned heap string.
    fn p2w_obj_repr_r(v: Value) -> Value;
    /// Operator-dunder dispatch for class instances — GENERATED per module
    /// (op codes above; `__eq__` includes reflected + identity fallback).
    /// BORROWS both operands; returns an owned value.
    fn p2w_obj_op(op: i32, a: Value, b: Value) -> Value;
    /// A `slice(start, stop, step)` instance, for `obj[1:3]` on an instance
    /// — GENERATED per module (the spliced `slice` class). BORROWS the
    /// bounds; returns an owned instance, or 0 when the program has none.
    fn p2w_make_slice(start: Value, stop: Value, step: Value) -> Value;
    /// Iteration on an instance — GENERATED per module. op 0 calls
    /// `__iter__`, op 1 `__next__` (BORROW obj; return owned); ops 2, 3, 4
    /// answer whether the class has `__next__`, `__getitem__`, `__iter__`
    /// (1 or 0). Asked first, so a method's result is never mistaken for
    /// "no method".
    fn p2w_obj_iterop(op: i32, obj: Value) -> Value;
    /// `obj[key] = value` through the class's `__setitem__` — GENERATED per
    /// module. BORROWS `obj`; `key` and `value` pass (owned) to the method.
    /// Returns 1, or 0 when the class has none (nothing was consumed).
    fn p2w_obj_setitem(obj: Value, key: Value, value: Value) -> i32;
    /// Class-variable fallback for an attribute miss — GENERATED per module
    /// (instance -> class-namespace chain; methods and true misses trap).
    /// BORROWS both; returns an owned value.
    fn p2w_classvar(obj: Value, name: Value) -> Value;
    /// The slot index of attribute `attr_id` in class `class_id`, or -1 —
    /// GENERATED per module from the classes' fixed attribute sets.
    fn p2w_slot_of(class_id: i32, attr_id: i32) -> i32;

    /// File capability, host-provided (like `p2w_putc`/`p2w_getc` — not
    /// generated per module). Per-filename capability checking lives
    /// entirely on the host side of this boundary (same width as the WASM
    /// backend's `get_field` — see HOST_INTERFACE.md, "not for student code"
    /// on raw `wasi:filesystem`); this crate only forwards and traps on -1.
    ///
    /// `name`/`mode`/`text` cross as a raw `(ptr, len)` pair with a
    /// genuinely pointer-width `ptr` — NOT via `p2w_str_ptr`/`p2w_str_len`.
    /// Those two return the string's address truncated to `i32`, which is
    /// correct only for the wasm32 *component* target (`src/component.rs`),
    /// where linear-memory addresses are natively 32-bit; on a real native
    /// process (the board, or this crate's own test host) `heap_base()` is
    /// an ordinary 64-bit pointer, and truncating it to `i32` and casting
    /// back on the C side produces a garbage address — segfaults on first
    /// use. This boundary extracts the pointer and length itself (via
    /// `str_as_str`, pointer-width-correct on every target) and passes the
    /// real pointer across, so the host shim does no unpacking at all.
    /// `readline`/`read` return an OWNED Value the host built via `p2w_str`
    /// (which already takes a `ptr`-typed, not `i32`-typed, pointer).
    fn p2w_host_file_open(
        name_ptr: *const u8,
        name_len: i32,
        mode_ptr: *const u8,
        mode_len: i32,
    ) -> i32;
    fn p2w_host_file_readline(handle: i32) -> Value;
    fn p2w_host_file_read(handle: i32) -> Value;
    fn p2w_host_file_write(handle: i32, text_ptr: *const u8, text_len: i32);
    fn p2w_host_file_close(handle: i32);
}

#[unsafe(no_mangle)]
pub extern "C" fn p2w_print(v: Value) {
    let _ = try_print(v);
}

fn try_print(v: Value) -> R<()> {
    try_write(v)?;
    unsafe { p2w_putc(b'\n') };
    Ok(())
}

/// Write one value's `str()` form with NO trailing newline — the building block
/// for `print(a, b, …)`, which interleaves single spaces and ends with one
/// newline (all emitted by the caller via [`p2w_write_char`]). Borrows `v`.
#[unsafe(no_mangle)]
pub extern "C" fn p2w_write(v: Value) {
    let _ = try_write(v);
}

fn try_write(v: Value) -> R<()> {
    // A program's own `__repr__` can print, or raise, so the whole text is made
    // before any of it is written, as in CPython.
    let text = Held(if holds_object(v) { try_str_of(v)? } else { 0 });
    let v = if text.0 != 0 { text.0 } else { v };
    write_value(v, &mut |c| unsafe { p2w_putc(c) })
}

/// Does this list, tuple, set or dict hold an instance, at any depth?
fn holds_object(v: Value) -> bool {
    if !is_heap(v) {
        return false;
    }
    let o = v as usize;
    let inside = |v: Value| is_obj(v) || holds_object(v);
    match obj_tag(v) {
        T_LIST | T_TUPLE | T_SET => (0..coll_len(o)).any(|i| inside(list_get(o, i))),
        T_DICT => (0..coll_len(o)).any(|i| inside(dict_key(o, i)) || inside(dict_val(o, i))),
        _ => false,
    }
}

/// Emit a single byte (a `print` separator space or the closing newline).
#[unsafe(no_mangle)]
pub extern "C" fn p2w_write_char(c: i32) {
    unsafe { p2w_putc(c as u8) };
}

/// A variable's value is about to be used: NameError if it has none yet. An
/// unset slot holds 0, which is no value's word. The compiler calls this only
/// where a read might come too early (src/unset.rs).
#[unsafe(no_mangle)]
pub extern "C" fn p2w_need_set(v: Value) {
    let _ = try_need_set(v);
}

fn try_need_set(v: Value) -> R<()> {
    if v == 0 {
        return Err(raise(&messages::NAME_USE_BEFORE_ASSIGN));
    }
    Ok(())
}

/// `input(prompt)` — write the prompt (no newline), then read one line from
/// the platform byte source into a fresh heap string. The trailing newline is
/// stripped (and `\r` ignored, for CRLF hosts). End-of-input ends the last
/// line; with nothing read at all it is CPython's EOFError. (A board waits for
/// its serial line instead, so it never gets there.) BORROWS `prompt` (`V_NONE` for none); returns an owned string.
#[unsafe(no_mangle)]
pub extern "C" fn p2w_input(prompt: Value) -> Value {
    or_zero(try_input(prompt))
}

fn try_input(prompt: Value) -> R<Value> {
    if is_heap(prompt) && obj_tag(prompt) == T_STR {
        for i in 0..str_len(prompt) {
            unsafe { p2w_putc(str_byte(prompt, i)) };
        }
    }
    let mut line = Text::new();
    loop {
        match unsafe { p2w_getc() } {
            c if c < 0 && line.len == 0 => return Err(raise(&messages::INPUT_END)),
            c if c < 0 || c == i32::from(b'\n') => return Ok(line.finish()),
            c if c == i32::from(b'\r') => {}
            c => line.push(c as u8),
        }
    }
}

/// `format(v, spec)` with the spec pre-parsed by the compiler (same contract
/// as the WASM backend's `$f64_fmt`/`$str_pad`): a float format (`float_kind`
/// is the type character, 0 for none) uses the exact value (`decimal.rs`); `align` is 0=left / 1=right /
/// 2=center / 3=auto (numbers right, everything else left). BORROWS `v`;
/// returns an owned string.
#[unsafe(no_mangle)]
pub extern "C" fn p2w_format(
    v: Value,
    float_kind: i32,
    prec: i32,
    width: i32,
    fill: i32,
    align: i32,
) -> Value {
    or_zero(try_format(v, float_kind, prec, width, fill, align))
}

fn try_format(v: Value, float_kind: i32, prec: i32, width: i32, fill: i32, align: i32) -> R<Value> {
    let s = if float_kind != 0 {
        float_text(try_unbox_float(v)?, float_kind as u8, prec)
    } else {
        try_str_of(v)?
    };
    let n = str_len(s);
    if width <= 0 || n >= width as usize {
        return Ok(s);
    }
    let eff_align = if align == 3 {
        // Auto: numbers right-align, everything else left (browser parity).
        if num(v).is_some() || is_float(v) {
            1
        } else {
            0
        }
    } else {
        align
    };
    let w = width as usize;
    let pad = w - n;
    let lp = match eff_align {
        1 => pad,
        2 => pad / 2,
        _ => 0,
    };
    let p = alloc(12 + w);
    wr(p, T_STR);
    wr(p + 4, 1);
    live_inc();
    wr(p + 8, w as u32);
    for i in 0..w {
        let b = if i < lp || i >= lp + n {
            fill as u8
        } else {
            str_byte(s, i - lp)
        };
        wr_byte(p + 12 + i, b);
    }
    p2w_release(s);
    Ok(p as Value)
}

/// A float format (`kind` is the type character: `f F e E g G %`, or `n`
/// for a precision with no type), from the float's exact value
/// (`decimal::format`), CPython's text exactly. The text is measured first,
/// then written straight into the new string, so any precision fits.
/// Returns an owned heap string.
fn float_text(x: f64, kind: u8, prec: i32) -> Value {
    let prec = prec.max(0) as u32;
    let mut len = 0usize;
    decimal::format(x, kind, prec, &mut |_| len += 1);
    let p = alloc(12 + len);
    wr(p, T_STR);
    wr(p + 4, 1);
    live_inc();
    wr(p + 8, len as u32);
    let mut i = 0usize;
    decimal::format(x, kind, prec, &mut |b| {
        wr_byte(p + 12 + i, b);
        i += 1;
    });
    p as Value
}

// --- math + random ----------------------------------------------------------
//
// Transcendentals are the CORE-MATH port the WASM backend compiled to WAT
// (src/math_wat.rs), so the two targets agree to the LAST BIT; the `libm`
// crate supplies only exact operations. xorshift64* below must stay
// bit-identical to the WAT `$rnd_next` and the Stepper's `rnd_next` — a
// divergence is a language fork.

fn math1(v: Value, f: fn(f64) -> f64) -> R<Value> {
    Ok(match fnum(v) {
        Some(x) => float_alloc(f(x)),
        None => return Err(raise_type(&messages::TYPE_EXPECTED_NUMBER, type_label(v))),
    })
}

/// `math1` with CPython's errors: nan from a number is a domain error, and
/// infinity from a finite one is past the range, or at a `pole` (log(0)) a
/// domain error.
fn math1_checked(v: Value, f: fn(f64) -> f64, pole: bool) -> R<Value> {
    let Some(x) = fnum(v) else {
        return Err(raise_type(&messages::TYPE_EXPECTED_NUMBER, type_label(v)));
    };
    let r = f(x);
    if r.is_nan() && !x.is_nan() {
        return Err(raise(&messages::MATH_DOMAIN));
    }
    if r.is_infinite() && x.is_finite() {
        return Err(raise(if pole {
            &messages::MATH_DOMAIN
        } else {
            &messages::MATH_RANGE
        }));
    }
    Ok(float_alloc(r))
}

#[unsafe(no_mangle)]
pub extern "C" fn p2w_math_exp(v: Value) -> Value {
    or_zero(try_math_exp(v))
}

fn try_math_exp(v: Value) -> R<Value> {
    math1_checked(v, crmath::cr_exp, false)
}
#[unsafe(no_mangle)]
pub extern "C" fn p2w_math_log(v: Value) -> Value {
    or_zero(try_math_log(v))
}

fn try_math_log(v: Value) -> R<Value> {
    math1_checked(v, crmath::cr_log, true)
}
#[unsafe(no_mangle)]
pub extern "C" fn p2w_math_log2(v: Value) -> Value {
    or_zero(try_math_log2(v))
}

fn try_math_log2(v: Value) -> R<Value> {
    math1_checked(v, crmath::cr_log2, true)
}
#[unsafe(no_mangle)]
pub extern "C" fn p2w_math_log10(v: Value) -> Value {
    or_zero(try_math_log10(v))
}

fn try_math_log10(v: Value) -> R<Value> {
    math1_checked(v, crmath::cr_log10, true)
}
fn math_test(v: Value, f: fn(f64) -> bool) -> R<Value> {
    Ok(match fnum(v) {
        Some(x) => make_bool(f(x)),
        None => return Err(raise_type(&messages::TYPE_EXPECTED_NUMBER, type_label(v))),
    })
}
#[unsafe(no_mangle)]
pub extern "C" fn p2w_math_isfinite(v: Value) -> Value {
    or_zero(try_math_isfinite(v))
}

fn try_math_isfinite(v: Value) -> R<Value> {
    math_test(v, f64::is_finite)
}
#[unsafe(no_mangle)]
pub extern "C" fn p2w_math_isinf(v: Value) -> Value {
    or_zero(try_math_isinf(v))
}

fn try_math_isinf(v: Value) -> R<Value> {
    math_test(v, f64::is_infinite)
}
#[unsafe(no_mangle)]
pub extern "C" fn p2w_math_isnan(v: Value) -> Value {
    or_zero(try_math_isnan(v))
}

fn try_math_isnan(v: Value) -> R<Value> {
    math_test(v, f64::is_nan)
}
#[unsafe(no_mangle)]
pub extern "C" fn p2w_math_sqrt(v: Value) -> Value {
    or_zero(try_math_sqrt(v))
}

fn try_math_sqrt(v: Value) -> R<Value> {
    math1_checked(v, libm::sqrt, false)
}
#[unsafe(no_mangle)]
pub extern "C" fn p2w_math_fabs(v: Value) -> Value {
    or_zero(try_math_fabs(v))
}

fn try_math_fabs(v: Value) -> R<Value> {
    math1(v, libm::fabs)
}

#[unsafe(no_mangle)]
pub extern "C" fn p2w_math_sin(v: Value) -> Value {
    or_zero(try_math_sin(v))
}

fn try_math_sin(v: Value) -> R<Value> {
    math1_checked(v, crmath::cr_sin, false)
}
#[unsafe(no_mangle)]
pub extern "C" fn p2w_math_cos(v: Value) -> Value {
    or_zero(try_math_cos(v))
}

fn try_math_cos(v: Value) -> R<Value> {
    math1_checked(v, crmath::cr_cos, false)
}
#[unsafe(no_mangle)]
pub extern "C" fn p2w_math_tan(v: Value) -> Value {
    or_zero(try_math_tan(v))
}

fn try_math_tan(v: Value) -> R<Value> {
    math1_checked(v, crmath::cr_tan, false)
}
#[unsafe(no_mangle)]
pub extern "C" fn p2w_math_asin(v: Value) -> Value {
    or_zero(try_math_asin(v))
}

fn try_math_asin(v: Value) -> R<Value> {
    math1_checked(v, crmath::cr_asin, false)
}
#[unsafe(no_mangle)]
pub extern "C" fn p2w_math_acos(v: Value) -> Value {
    or_zero(try_math_acos(v))
}

fn try_math_acos(v: Value) -> R<Value> {
    math1_checked(v, crmath::cr_acos, false)
}
#[unsafe(no_mangle)]
pub extern "C" fn p2w_math_atan(v: Value) -> Value {
    or_zero(try_math_atan(v))
}

fn try_math_atan(v: Value) -> R<Value> {
    math1(v, crmath::cr_atan)
}
#[unsafe(no_mangle)]
pub extern "C" fn p2w_math_tanh(v: Value) -> Value {
    or_zero(try_math_tanh(v))
}

fn try_math_tanh(v: Value) -> R<Value> {
    math1(v, crmath::cr_tanh)
}

/// CPython's `degToRad` / `radToDeg`: one multiply by `pi / 180` or
/// `180 / pi`, bit-identical to CPython and to the compiler's constants.
const RAD_PER_DEG: f64 = core::f64::consts::PI / 180.0;
const DEG_PER_RAD: f64 = 180.0 / core::f64::consts::PI;
#[unsafe(no_mangle)]
pub extern "C" fn p2w_math_radians(v: Value) -> Value {
    or_zero(try_math_radians(v))
}

fn try_math_radians(v: Value) -> R<Value> {
    math1(v, |x| x * RAD_PER_DEG)
}
#[unsafe(no_mangle)]
pub extern "C" fn p2w_math_degrees(v: Value) -> Value {
    or_zero(try_math_degrees(v))
}

fn try_math_degrees(v: Value) -> R<Value> {
    math1(v, |x| x * DEG_PER_RAD)
}

/// `math.floor`/`.ceil`/`.trunc` — CPython returns an `int`, not a float
/// (unlike `fabs`/`sqrt`/etc).
fn math1_to_int(v: Value, f: fn(f64) -> f64) -> R<Value> {
    Ok(match fnum(v) {
        Some(x) => make_int(float_to_int(f(x))?),
        None => return Err(raise_type(&messages::TYPE_EXPECTED_NUMBER, type_label(v))),
    })
}
#[unsafe(no_mangle)]
pub extern "C" fn p2w_math_floor(v: Value) -> Value {
    or_zero(try_math_floor(v))
}

fn try_math_floor(v: Value) -> R<Value> {
    math1_to_int(v, libm::floor)
}
#[unsafe(no_mangle)]
pub extern "C" fn p2w_math_ceil(v: Value) -> Value {
    or_zero(try_math_ceil(v))
}

fn try_math_ceil(v: Value) -> R<Value> {
    math1_to_int(v, libm::ceil)
}
#[unsafe(no_mangle)]
pub extern "C" fn p2w_math_trunc(v: Value) -> Value {
    or_zero(try_math_trunc(v))
}

fn try_math_trunc(v: Value) -> R<Value> {
    math1_to_int(v, libm::trunc)
}

/// `math.pow` is ALWAYS float (CPython), unlike the `**` operator.
#[unsafe(no_mangle)]
pub extern "C" fn p2w_math_pow(a: Value, b: Value) -> Value {
    or_zero(try_math_pow(a, b))
}

fn try_math_pow(a: Value, b: Value) -> R<Value> {
    Ok(match (fnum(a), fnum(b)) {
        (Some(x), Some(y)) => float_alloc(checked_pow(
            x,
            y,
            &messages::MATH_DOMAIN,
            &messages::MATH_DOMAIN,
        )?),
        _ => return Err(raise_num2(a, b)),
    })
}

/// `math.atan2(y, x)` — the angle of the point (x, y), in radians.
#[unsafe(no_mangle)]
pub extern "C" fn p2w_math_atan2(a: Value, b: Value) -> Value {
    or_zero(try_math_atan2(a, b))
}

fn try_math_atan2(a: Value, b: Value) -> R<Value> {
    Ok(match (fnum(a), fnum(b)) {
        (Some(y), Some(x)) => float_alloc(crmath::cr_atan2(y, x)),
        _ => return Err(raise_num2(a, b)),
    })
}
/// `math.hypot(x, y)` — the distance from the origin to (x, y).
#[unsafe(no_mangle)]
pub extern "C" fn p2w_math_hypot(a: Value, b: Value) -> Value {
    or_zero(try_math_hypot(a, b))
}

fn try_math_hypot(a: Value, b: Value) -> R<Value> {
    Ok(match (fnum(a), fnum(b)) {
        (Some(x), Some(y)) => float_alloc(crmath::cr_hypot(x, y)),
        _ => return Err(raise_num2(a, b)),
    })
}

static mut RND: u64 = 1;

/// xorshift64* (12/25/27, Vigna's multiplier).
fn rnd_next() -> u64 {
    unsafe {
        let mut x = RND;
        x ^= x >> 12;
        x ^= x << 25;
        x ^= x >> 27;
        RND = x;
        x.wrapping_mul(2685821657736338717)
    }
}

/// Force an odd nonzero state, then churn three times so nearby seeds
/// don't start with nearby outputs — identical to the WAT `$rnd_init`.
fn rnd_seed(seed: i32) {
    unsafe { RND = ((seed as u32 as u64) << 1) | 1 };
    for _ in 0..3 {
        rnd_next();
    }
}

/// Called once where `import random` appears: seed from the host.
#[unsafe(no_mangle)]
pub extern "C" fn p2w_rnd_init() {
    rnd_seed(unsafe { p2w_host_seed() });
}

#[unsafe(no_mangle)]
pub extern "C" fn p2w_rnd_seed(n: Value) {
    let _ = try_rnd_seed(n);
}

fn try_rnd_seed(n: Value) -> R<()> {
    match num(n) {
        Some(x) => rnd_seed(x as i32),
        None => return Err(raise_type(&messages::TYPE_EXPECTED_NUMBER, type_label(n))),
    }
    Ok(())
}

/// 53 uniform bits -> [0, 1), CPython's random() range.
#[unsafe(no_mangle)]
pub extern "C" fn p2w_random() -> Value {
    float_alloc((rnd_next() >> 11) as f64 * 1.110_223_024_625_156_5e-16)
}

/// Inclusive randint. The span fits u64 even at full i32 range, so the
/// modulo is exact; bias is negligible against a 64-bit draw.
#[unsafe(no_mangle)]
pub extern "C" fn p2w_randint(a: Value, b: Value) -> Value {
    or_zero(try_randint(a, b))
}

fn try_randint(a: Value, b: Value) -> R<Value> {
    let (Some(a), Some(b)) = (num(a), num(b)) else {
        return Err(raise_num2(a, b));
    };
    if a > b {
        return Err(raise(&messages::VALUE_RANDINT_ORDER));
    }
    let span = (b - a + 1) as u64;
    Ok(make_int(a + (rnd_next() % span) as i64))
}

/// A uniform element of any container `p2w_len` accepts (owned).
#[unsafe(no_mangle)]
pub extern "C" fn p2w_choice(xs: Value) -> Value {
    or_zero(try_choice(xs))
}

fn try_choice(xs: Value) -> R<Value> {
    demote(xs); // packed -> list (see demote)
    if !(is_heap(xs) && matches!(obj_tag(xs), T_STR | T_LIST | T_DICT | T_SET | T_TUPLE)) {
        return Err(raise_type(&messages::TYPE_NO_LEN, type_label(xs)));
    }
    let n = container_len(xs);
    if n == 0 {
        return Err(raise(&messages::INDEX_CHOICE_EMPTY));
    }
    element_at(xs, (rnd_next() % n as u64) as usize)
}

/// Fisher–Yates, in place, high index down to 1 (raw slot swaps — net-zero
/// ownership, no retain/release needed).
#[unsafe(no_mangle)]
pub extern "C" fn p2w_shuffle(xs: Value) {
    let _ = try_shuffle(xs);
}

fn try_shuffle(xs: Value) -> R<()> {
    demote(xs); // packed -> list (see demote)
    if !(is_heap(xs) && obj_tag(xs) == T_LIST) {
        return Err(raise_type(&messages::TYPE_NO_LEN, type_label(xs)));
    }
    let o = xs as usize;
    let mut i = coll_len(o).saturating_sub(1);
    while i > 0 {
        let j = (rnd_next() % (i as u64 + 1)) as usize;
        let (a, b) = (list_get(o, i), list_get(o, j));
        list_set_at(o, i, b);
        list_set_at(o, j, a);
        i -= 1;
    }
    Ok(())
}

// --- errors ------------------------------------------------------------------
//
// A function that can fail returns `R`, and `?` passes the error up. The error
// itself is the CURRENT ERROR, below, in fixed memory: raising one takes
// nothing from the heap, so running out of memory can't break error handling.
// At the edge to compiled code a failed call returns 0, which is no value's
// word (`or_zero`). See docs/EXCEPTIONS.md, "How native carries an error out".

/// An error is on its way out. `CURRENT` says which.
#[must_use]
#[derive(Debug)]
pub struct Raised(());
type R<T> = Result<T, Raised>;

/// A value this function owns, released when it goes out of scope, so an early
/// `?` can't leak it. `give` hands it on instead.
struct Held(Value);
impl Held {
    fn give(self) -> Value {
        let v = self.0;
        core::mem::forget(self);
        v
    }
}
impl Drop for Held {
    fn drop(&mut self) {
        p2w_release(self.0);
    }
}

/// Text written a byte at a time, growing as it goes. One pass matters: the
/// text can come from a program's own `__repr__`, which must run once, and
/// could be longer if it ran again.
struct Text {
    buf: Held,
    cap: usize,
    len: usize,
}
impl Text {
    fn new() -> Text {
        let mut text = Text {
            buf: Held(0), // nothing yet: releasing 0 does nothing
            cap: 0,
            len: 0,
        };
        text.grow(32);
        text
    }
    fn grow(&mut self, cap: usize) {
        let p = alloc(12 + cap);
        wr(p, T_STR);
        wr(p + 4, 1);
        live_inc();
        for i in 0..self.len {
            wr_byte(p + 12 + i, str_byte(self.buf.0, i));
        }
        wr(p + 8, self.len as u32);
        self.buf = Held(p as Value); // releases the old one
        self.cap = cap;
    }
    fn push(&mut self, b: u8) {
        if self.len == self.cap {
            self.grow(self.cap * 2);
        }
        let p = self.buf.0 as usize;
        wr_byte(p + 12 + self.len, b);
        self.len += 1;
        wr(p + 8, self.len as u32);
    }
    /// The finished string, in no more memory than it needs.
    fn finish(self) -> Value {
        str_alloc_sized(self.len, |i| str_byte(self.buf.0, i))
    }
}

/// What goes in a message's slot. Kept as a value: the text is made only if
/// something prints the error.
#[derive(Clone, Copy)]
enum Fill {
    Word(&'static str),
    Num(i32),
    /// A string, as itself.
    Text(Value),
    /// Any value, as `repr()` shows it.
    Repr(Value),
}

impl Fill {
    fn value(self) -> Value {
        match self {
            Fill::Text(v) | Fill::Repr(v) => v,
            Fill::Word(_) | Fill::Num(_) => 0,
        }
    }
}

/// An error: its message (which names its class) and what fills it. A fill
/// whose name is "" goes in every slot.
#[derive(Clone, Copy)]
struct Error {
    msg: &'static messages::Msg,
    fills: [(&'static str, Fill); 3],
}

/// The error on its way out, or being handled. It owns the values it holds.
static mut CURRENT: Option<Error> = None;

/// How many `try`s the program is inside. At 0 nothing can catch an error, so
/// raising one stops the program at once, and `R`'s `Err` is never seen.
static mut CATCHING: u32 = 0;

/// 1 while an error is on its way out, for compiled code to look at after a
/// call whose result can't say so (src/unwind.rs). Not the same as `CURRENT`
/// being set: a handler still has its error while its body runs.
#[unsafe(no_mangle)]
static mut P2W_ERROR: i32 = 0;

fn pending() -> bool {
    unsafe { P2W_ERROR != 0 }
}

fn raise_error(e: Error) -> Raised {
    if unsafe { CATCHING } == 0 || !e.msg.catchable {
        stop_with(&e);
    }
    for (_, f) in e.fills {
        p2w_retain(f.value());
    }
    clear_error();
    unsafe {
        CURRENT = Some(e);
        P2W_ERROR = 1;
    }
    Raised(())
}

/// Forget the current error, releasing what it holds.
fn clear_error() {
    unsafe { P2W_ERROR = 0 };
    if let Some(e) = unsafe { (*core::ptr::addr_of_mut!(CURRENT)).take() } {
        release_fills(&e);
    }
}

fn release_fills(e: &Error) {
    for (_, f) in e.fills {
        p2w_release(f.value());
    }
}

/// Entering a `try`: from here an error comes back instead of stopping the
/// program.
#[unsafe(no_mangle)]
pub extern "C" fn p2w_try_enter() {
    unsafe { CATCHING += 1 };
}

/// Leaving a `try`, whichever way.
#[unsafe(no_mangle)]
pub extern "C" fn p2w_try_leave() {
    unsafe { CATCHING -= 1 };
}

/// The current error has been dealt with.
#[unsafe(no_mangle)]
pub extern "C" fn p2w_error_clear() {
    clear_error();
}

/// A handler has the error now: it is no longer on its way out. Returns its
/// class, a number in `messages::CLASSES`.
#[unsafe(no_mangle)]
pub extern "C" fn p2w_error_class() -> i32 {
    unsafe { P2W_ERROR = 0 };
    let e = unsafe { *core::ptr::addr_of!(CURRENT) };
    let Some(e) = e else {
        stop("internal: no error to handle");
    };
    let text = match e.fills[0] {
        ("class", Fill::Text(v)) => str_as_str(v), // the program's own `raise`
        _ => e.msg.text,
    };
    let name = text.split(':').next().unwrap_or(text);
    messages::class_number(name).unwrap_or(0) as i32
}

/// No clause here is for the error: it goes on outward. With nothing left to
/// catch it, this is where the program stops.
#[unsafe(no_mangle)]
pub extern "C" fn p2w_error_on() {
    let e = unsafe { *core::ptr::addr_of!(CURRENT) };
    let Some(e) = e else {
        stop("internal: no error to pass on");
    };
    if unsafe { CATCHING } == 0 {
        stop_with(&e);
    }
    unsafe { P2W_ERROR = 1 };
}

/// What `print(e)` shows: the error's message without its class.
#[unsafe(no_mangle)]
pub extern "C" fn p2w_error_text() -> Value {
    // Out of `CURRENT` while its text is made: a `__repr__` of the program's
    // could raise, and would take its place.
    let e = unsafe { (*core::ptr::addr_of_mut!(CURRENT)).take() };
    let Some(e) = e else {
        stop("internal: no error to show");
    };
    let mut text = Text::new();
    // `Class: words`, from after the first ": ".
    let mut seen = 0;
    write_error(&e, &mut |b| match seen {
        2 => text.push(b),
        1 => seen = 2,
        _ => seen = (b == b':') as u8,
    });
    if pending() {
        release_fills(&e);
        return 0;
    }
    unsafe { CURRENT = Some(e) };
    text.finish()
}

/// Where a function keeps an error for `raise` alone, or while a `finally`
/// runs: 18 words on its stack, the first 0 when there is none.
#[repr(C)]
struct Saved {
    held: usize,
    error: core::mem::MaybeUninit<Error>,
}
const _: () = assert!(size_of::<Saved>() <= 18 * size_of::<usize>());

/// Keep the current error in `to`, instead of what was there.
///
/// # Safety
/// `to` points at 18 aligned words, the first 0 or left by this function.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn p2w_error_save(to: *mut core::ffi::c_void) {
    unsafe { p2w_error_drop(to) };
    let to = to.cast::<Saved>();
    unsafe {
        P2W_ERROR = 0;
        if let Some(e) = (*core::ptr::addr_of_mut!(CURRENT)).take() {
            (*to).error.write(e);
            (*to).held = 1;
        }
    }
}

/// Raise the error kept in `from` again.
///
/// # Safety
/// As `p2w_error_save`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn p2w_error_again(from: *mut core::ffi::c_void) {
    clear_error();
    let from = from.cast::<Saved>();
    unsafe {
        if (*from).held != 0 {
            (*from).held = 0;
            CURRENT = Some((*from).error.assume_init_read());
        }
    }
    p2w_error_on();
}

/// Forget the error kept in `at`, if there is one.
///
/// # Safety
/// As `p2w_error_save`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn p2w_error_drop(at: *mut core::ffi::c_void) {
    let at = at.cast::<Saved>();
    unsafe {
        if (*at).held != 0 {
            (*at).held = 0;
            release_fills(&(*at).error.assume_init_read());
        }
    }
}

const NO_FILL: (&str, Fill) = ("-", Fill::Word(""));

/// Raise a message with nothing to fill in.
fn raise(msg: &'static messages::Msg) -> Raised {
    raise_error(Error {
        msg,
        fills: [NO_FILL; 3],
    })
}

/// Raise a message with the same thing, usually a type's name, in every slot.
fn raise_type(msg: &'static messages::Msg, ty: &'static str) -> Raised {
    raise_error(Error {
        msg,
        fills: [("", Fill::Word(ty)), NO_FILL, NO_FILL],
    })
}

/// Raise a message that quotes the program's own text, the string `v`.
fn raise_text(msg: &'static messages::Msg, v: Value) -> Raised {
    raise_error(Error {
        msg,
        fills: [("", Fill::Text(v)), NO_FILL, NO_FILL],
    })
}

fn raise_named(msg: &'static messages::Msg, [a, b]: [(&'static str, Fill); 2]) -> Raised {
    raise_error(Error {
        msg,
        fills: [a, b, NO_FILL],
    })
}

/// A wrong type where numbers were needed: blame the first operand that isn't
/// numeric, the compiled helpers' order.
fn raise_num2(a: Value, b: Value) -> Raised {
    let blame = if fnum(a).is_none() { a } else { b };
    raise_type(&messages::TYPE_EXPECTED_NUMBER, type_label(blame))
}

/// KeyError with the key's repr.
fn raise_key(key: Value) -> Raised {
    raise_error(Error {
        msg: &messages::KEY_MISSING,
        fills: [("", Fill::Repr(key)), NO_FILL, NO_FILL],
    })
}

/// A function's result for compiled code: 0 for an error, now current.
fn or_zero(r: R<Value>) -> Value {
    r.unwrap_or(0)
}

/// The result of a call into compiled code, which leaves an error current.
fn came_back<T>(v: T) -> R<T> {
    if pending() { Err(Raised(())) } else { Ok(v) }
}

// Methods the runtime calls in the program's classes. Any of them can raise.
fn call_obj_op(op: i32, a: Value, b: Value) -> R<Value> {
    came_back(unsafe { p2w_obj_op(op, a, b) })
}
fn call_obj_repr(v: Value) -> R<Value> {
    came_back(unsafe { p2w_obj_repr(v) })
}
fn call_obj_repr_r(v: Value) -> R<Value> {
    came_back(unsafe { p2w_obj_repr_r(v) })
}
fn call_obj_float(v: Value) -> R<Value> {
    came_back(unsafe { p2w_obj_float(v) })
}
fn call_make_slice(start: Value, stop: Value, step: Value) -> R<Value> {
    came_back(unsafe { p2w_make_slice(start, stop, step) })
}
fn call_obj_iterop(op: i32, obj: Value) -> R<Value> {
    came_back(unsafe { p2w_obj_iterop(op, obj) })
}
fn call_obj_setitem(obj: Value, key: Value, value: Value) -> R<i32> {
    came_back(unsafe { p2w_obj_setitem(obj, key, value) })
}
fn call_classvar(obj: Value, name: Value) -> R<Value> {
    came_back(unsafe { p2w_classvar(obj, name) })
}

/// Write an error's text, `Class: words`, a byte at a time.
fn write_error(e: &Error, emit: &mut dyn FnMut(u8)) {
    let mut rest = e.msg.text;
    while let Some(i) = rest.find('{') {
        rest[..i].bytes().for_each(&mut *emit);
        let Some(n) = rest[i..].find('}') else { break };
        let slot = &rest[i + 1..i + n];
        if let Some((_, f)) = e.fills.iter().find(|(k, _)| k.is_empty() || *k == slot) {
            write_fill(*f, emit);
        }
        rest = &rest[i + n + 1..];
    }
    rest.bytes().for_each(&mut *emit);
}

fn write_fill(f: Fill, emit: &mut dyn FnMut(u8)) {
    match f {
        Fill::Word(w) => w.bytes().for_each(&mut *emit),
        Fill::Num(n) => write_int(i64::from(n), &mut |b| emit(b)),
        Fill::Text(v) => str_as_str(v).bytes().for_each(&mut *emit),
        Fill::Repr(v) if is_heap(v) && obj_tag(v) == T_STR => {
            emit(b'\'');
            str_as_str(v).bytes().for_each(&mut *emit);
            emit(b'\'');
        }
        // A `__repr__` that raises here has no better error to give.
        Fill::Repr(v) => {
            let _ = write_value(v, &mut |b| emit(b));
        }
    }
}

/// The Python type name of a value — fills a message's `{type}` slot.
/// Instances say 'object': the class NAME lives in module data this runtime
/// cannot see (a recorded gap vs the WASM backend, which prints it).
fn type_label(v: Value) -> &'static str {
    if v == V_NONE {
        return "NoneType";
    }
    if v == V_TRUE || v == V_FALSE {
        return "bool";
    }
    if is_int(v) {
        return "int";
    }
    if !is_heap(v) {
        return "object";
    }
    match obj_tag(v) {
        T_STR => "str",
        T_FLOAT => "float",
        T_LIST | T_IARRAY | T_FARRAY => "list",
        T_DICT => "dict",
        T_SET if is_frozen(v) => "frozenset",
        T_SET => "set",
        T_TUPLE => "tuple",
        T_ITER => iter_type_name(v),
        _ => "object",
    }
}

/// Borrow a heap string's bytes as `&str` (runtime strings are UTF-8 by
/// construction). Only used by trap fills, which never return, so the value
/// stays live for the borrow's whole life.
fn str_as_str<'a>(v: Value) -> &'a str {
    unsafe {
        let bytes = core::slice::from_raw_parts(heap_base().add(v as usize + 12), str_len(v));
        core::str::from_utf8_unchecked(bytes)
    }
}

// What happens to a program that can't go on is its host's business, never
// the runtime's: a page shows the message, a server starts a new copy, a robot
// waits for a person (docs/EXCEPTIONS.md, "When a program stops").
#[cfg(not(any(test, kani)))]
unsafe extern "C" {
    /// Put everything the program controls into its safe state: a robot's
    /// motors off. Called first, before the message. It must be quick, must
    /// work whatever state the program is in, and must not run its code.
    fn p2w_host_make_safe();
    /// The program is over and its message is printed. Never returns.
    fn p2w_host_stopped() -> !;
}

/// Stop the program with plain words: out of memory, whole-number overflow, or
/// a check that only a bug in the compiler could fail.
fn stop(words: &'static str) -> ! {
    const WORDS: messages::Msg = messages::fatal("words", "{words}");
    stop_with(&Error {
        msg: &WORDS,
        fills: [("words", Fill::Word(words)), NO_FILL, NO_FILL],
    })
}

/// Stop the program on an error nothing can catch, or nothing did. SAY WHAT
/// HAPPENED: a board that only froze would be no help to a student used to
/// the browser's message.
fn stop_with(e: &Error) -> ! {
    // Kani links no `std`, and proves nothing about the words.
    #[cfg(kani)]
    panic!("p2w runtime trap: {}", e.msg.text);
    #[cfg(all(test, not(kani)))]
    {
        let mut said = std::vec::Vec::new();
        write_error(e, &mut |b| said.push(b));
        let said = std::string::String::from_utf8_lossy(&said);
        panic!("p2w runtime trap: {said}");
    }
    #[cfg(not(any(test, kani)))]
    unsafe {
        // Before a letter is printed: a serial line takes milliseconds, and a
        // robot would drive on through them.
        p2w_host_make_safe();
        // A newline first, matching the WASM raisers, so the message never
        // lands mid-line after a partial `print`.
        p2w_putc(b'\n');
        write_error(e, &mut |b| p2w_putc(b));
        p2w_putc(b'\n');
        p2w_host_stopped()
    }
}

/// Panic handler for `no_std` artifacts — the host run-oracle's static lib and
/// the eventual bare-metal device build. (Under `cfg(test)` and `cfg(kani)`
/// the crate links `std`, which supplies its own handler, so this is
/// excluded there.) Anything that panics here — a Rust overflow check, say —
/// is an unrecoverable bug, so it stops the program like `trap`.
#[cfg(not(any(test, kani)))]
#[panic_handler]
fn panic(_info: &core::panic::PanicInfo) -> ! {
    unsafe {
        p2w_host_make_safe();
        p2w_host_stopped()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn fmt_float(x: f64) -> String {
        let mut s = Vec::new();
        write_float(x, &mut |b| s.push(b));
        String::from_utf8(s).unwrap()
    }

    /// floor_div/floor_mod against Python's definition for every pair of
    /// 12-bit operands (the Kani proof is bounded to 8 bits; see
    /// proofs::floor_div_and_mod_are_pythons). 2**24 pairs: native only.
    #[test]
    #[cfg_attr(miri, ignore)]
    fn floor_div_matches_python_on_every_12_bit_pair() {
        for x in -2048..=2047i64 {
            for y in -2048..=2047i64 {
                if y == 0 {
                    continue;
                }
                let (q, r) = (floor_div(x, y), floor_mod(x, y));
                assert!(q * y + r == x, "{x} {y}");
                assert!(r == 0 || (r < 0) == (y < 0), "{x} {y}");
                assert!(r.abs() < y.abs(), "{x} {y}");
            }
        }
    }

    /// An error kept for `raise` alone survives another raised and handled in
    /// between, and every way of finishing with it releases it.
    #[test]
    fn a_kept_error_is_raised_again_as_it_was() {
        let _g = heap_guard();
        let at = |s: &mut [usize; 18]| s.as_mut_ptr().cast::<core::ffi::c_void>();
        let number = |name: &str| messages::class_number(name).unwrap() as i32;
        let text = || {
            let t = p2w_error_text();
            let s = std::string::String::from(str_as_str(t));
            p2w_release(t);
            s
        };
        let before = p2w_live();
        let (mut a, mut b) = ([0usize; 18], [0usize; 18]);
        p2w_try_enter();
        let key = str_val("lidar");
        let _ = raise_key(key);
        p2w_release(key);
        assert_eq!(p2w_error_class(), number("KeyError"));
        assert!(!pending());
        assert_eq!(text(), "'lidar'");
        unsafe { p2w_error_save(at(&mut a)) };
        // Another, raised and handled while the first is kept.
        let (class, words) = (str_val("ValueError"), str_val("a: b"));
        p2w_raise(class, words);
        p2w_release(class);
        p2w_release(words);
        assert!(pending());
        assert_eq!(p2w_error_class(), number("ValueError"));
        assert_eq!(text(), "a: b");
        p2w_error_clear();
        unsafe { p2w_error_again(at(&mut a)) };
        assert!(pending());
        assert_eq!(p2w_error_class(), number("KeyError"));
        // Kept twice in the same place, then dropped, also when empty.
        unsafe {
            p2w_error_save(at(&mut b));
            let _ = raise(&messages::ZERO_DIVISION);
            p2w_error_save(at(&mut b));
            p2w_error_drop(at(&mut b));
            p2w_error_drop(at(&mut b));
        }
        // No message at all.
        let (class, words) = (str_val("OSError"), str_val(""));
        p2w_raise(class, words);
        p2w_release(class);
        p2w_release(words);
        assert_eq!(p2w_error_class(), number("OSError"));
        assert_eq!(text(), "");
        p2w_error_clear();
        p2w_try_leave();
        assert_eq!(p2w_live(), before);
    }

    /// Each class comes before the ones below it, inside its parent's range.
    #[test]
    fn error_classes_are_ranges() {
        fn end(i: usize) -> usize {
            i + messages::CLASSES[i].below
        }
        assert_eq!(end(0), messages::CLASSES.len() - 1);
        for (name, parent) in [
            ("ZeroDivisionError", "ArithmeticError"),
            ("OverflowError", "ArithmeticError"),
            ("IndexError", "LookupError"),
            ("KeyError", "LookupError"),
            ("FileNotFoundError", "OSError"),
            ("NotImplementedError", "RuntimeError"),
        ] {
            let n = messages::class_number(name).unwrap();
            let p = messages::class_number(parent).unwrap();
            assert!(p < n && n <= end(p), "{name}");
        }
        let under: usize = (1..messages::CLASSES.len())
            .filter(|&p| messages::CLASSES[p].below > 0)
            .map(|p| messages::CLASSES[p].below)
            .sum();
        assert_eq!(under, 6, "a parent is missing from this test");
    }

    /// With something catching, a failed call returns 0, leaves the right
    /// error current, and releases all it took over or had made: exactly what
    /// was alive before is alive after.
    #[test]
    fn a_caught_error_comes_back_and_leaks_nothing() {
        let _g = heap_guard();
        unsafe { CATCHING = 1 };
        let m0 = |v: Value, n: &str| unsafe { p2w_method0(v, n.as_ptr(), n.len() as i32) };
        let m1 =
            |v: Value, n: &str, a: Value| unsafe { p2w_method1(v, n.as_ptr(), n.len() as i32, a) };
        let m2 = |v: Value, n: &str, a: Value, b: Value| unsafe {
            p2w_method2(v, n.as_ptr(), n.len() as i32, a, b)
        };
        let list = |items: &[Value]| {
            let l = p2w_list_new();
            for &v in items {
                p2w_list_append(l, v);
            }
            l
        };
        let int = p2w_int;
        let s = str_val;
        // Each case makes its values, fails, and releases only what it still
        // owns: arguments a call takes over are the call's to release.
        type Case<'a> = (&'a str, &'a str, &'a dyn Fn() -> Value);
        let borrowed = |v: Value, f: &dyn Fn(Value) -> Value| {
            let r = f(v);
            p2w_release(v);
            r
        };
        let cases: &[Case] = &[
            (
                "str - int",
                "TypeError: expected a number, got 'str'",
                &|| borrowed(s("a"), &|a| p2w_sub(a, int(1))),
            ),
            ("1 / 0", "ZeroDivisionError: division by zero", &|| {
                p2w_div(int(1), int(0))
            }),
            ("big / 0", "ZeroDivisionError: division by zero", &|| {
                borrowed(int(2_000_000_000), &|a| p2w_floordiv(a, int(0)))
            }),
            ("xs[9]", "IndexError: list index out of range", &|| {
                borrowed(list(&[s("a")]), &|l| p2w_index(l, int(9)))
            }),
            ("d['k']", "KeyError: 'k'", &|| {
                borrowed(p2w_dict_new(), &|d| borrowed(s("k"), &|k| p2w_index(d, k)))
            }),
            (
                "xs[9] = 'v'",
                "IndexError: list index out of range",
                &|| {
                    borrowed(list(&[int(1)]), &|l| {
                        p2w_setindex(l, int(9), s("v"));
                        0
                    })
                },
            ),
            (
                "'ab'[0] = 'v'",
                "TypeError: 'str' object does not support item assignment",
                &|| {
                    borrowed(s("ab"), &|x| {
                        p2w_setindex(x, int(0), s("v"));
                        0
                    })
                },
            ),
            (
                "d[[1]] = 'v'",
                "TypeError: unhashable type: 'list'",
                &|| {
                    borrowed(p2w_dict_new(), &|d| {
                        p2w_setindex(d, list(&[int(1)]), s("v"));
                        0
                    })
                },
            ),
            ("s.add([1])", "TypeError: unhashable type: 'list'", &|| {
                borrowed(p2w_set_new(), &|x| m1(x, "add", list(&[int(1)])))
            }),
            ("set([[1]])", "TypeError: unhashable type: 'list'", &|| {
                borrowed(list(&[s("a"), list(&[int(1)])]), &|v| p2w_set_of(v))
            }),
            (
                "int('x')",
                "ValueError: invalid literal for int() with base 10: 'x'",
                &|| borrowed(s("x"), &|v| p2w_int_of(v)),
            ),
            (
                "float('x')",
                "ValueError: could not convert string to float: 'x'",
                &|| borrowed(s("x"), &|v| p2w_float_of(v)),
            ),
            (
                "','.join(['a', 1])",
                "TypeError: sequence item 1: expected str instance, int found",
                &|| borrowed(s(","), &|c| m1(c, "join", list(&[s("a"), int(1)]))),
            ),
            ("'ab'.split('')", "ValueError: empty separator", &|| {
                borrowed(s("ab"), &|x| m1(x, "split", s("")))
            }),
            (
                "'ab'.nope()",
                "AttributeError: 'str' object has no attribute 'nope'",
                &|| borrowed(s("ab"), &|x| m0(x, "nope")),
            ),
            (
                "'ab'.nope('a')",
                "AttributeError: 'str' object has no attribute 'nope'",
                &|| borrowed(s("ab"), &|x| m1(x, "nope", s("a"))),
            ),
            (
                "'ab'.nope('a', 'b')",
                "AttributeError: 'str' object has no attribute 'nope'",
                &|| borrowed(s("ab"), &|x| m2(x, "nope", s("a"), s("b"))),
            ),
            (
                "xs.remove('z')",
                "ValueError: list.remove(x): x not in list",
                &|| borrowed(list(&[s("a")]), &|l| m1(l, "remove", s("z"))),
            ),
            (
                "xs.insert('a', 'b')",
                "TypeError: 'str' object cannot be interpreted as an integer",
                &|| borrowed(list(&[s("a")]), &|l| m2(l, "insert", s("a"), s("b"))),
            ),
            ("xs.pop(9)", "IndexError: pop index out of range", &|| {
                borrowed(list(&[s("a")]), &|l| m1(l, "pop", int(9)))
            }),
            ("xs.extend(5)", "", &|| {
                borrowed(list(&[s("a")]), &|l| m1(l, "extend", int(5)))
            }),
            (
                "[2, 'a'].sort()",
                "TypeError: expected a number, got 'str'",
                &|| borrowed(list(&[int(2), s("a")]), &|l| m0(l, "sort")),
            ),
            (
                "sorted([2, 'a'])",
                "TypeError: expected a number, got 'str'",
                &|| borrowed(list(&[int(2), s("a")]), &|l| p2w_sorted(l, V_FALSE)),
            ),
            ("d.pop('k')", "KeyError: 'k'", &|| {
                borrowed(p2w_dict_new(), &|d| m1(d, "pop", s("k")))
            }),
            (
                "d.pop([1], 'v')",
                "TypeError: unhashable type: 'list'",
                &|| borrowed(p2w_dict_new(), &|d| m2(d, "pop", list(&[int(1)]), s("v"))),
            ),
            (
                "d.get([1], 'v')",
                "TypeError: unhashable type: 'list'",
                &|| borrowed(p2w_dict_new(), &|d| m2(d, "get", list(&[int(1)]), s("v"))),
            ),
            (
                "d.setdefault([1], 'v')",
                "TypeError: unhashable type: 'list'",
                &|| {
                    borrowed(p2w_dict_new(), &|d| {
                        m2(d, "setdefault", list(&[int(1)]), s("v"))
                    })
                },
            ),
            (
                "d.update(5)",
                "TypeError: 'int' object is not iterable",
                &|| borrowed(p2w_dict_new(), &|d| m1(d, "update", int(5))),
            ),
            ("{1}.union(5)", "", &|| {
                borrowed(p2w_set_new(), &|x| m1(x, "union", int(5)))
            }),
            (
                "{1}.union([[1]])",
                "TypeError: unhashable type: 'list'",
                &|| borrowed(p2w_set_new(), &|x| m1(x, "union", list(&[list(&[int(1)])]))),
            ),
            ("{1}.remove('z')", "KeyError: 'z'", &|| {
                borrowed(p2w_set_new(), &|x| m1(x, "remove", s("z")))
            }),
            (
                "min([2, 'a'])",
                "TypeError: expected a number, got 'str'",
                &|| borrowed(list(&[int(2), s("a")]), &|v| p2w_min(v)),
            ),
            (
                "sum(['a'])",
                "TypeError: expected a number, got 'str'",
                &|| borrowed(list(&[int(2_000_000_000), s("a")]), &|v| p2w_sum(v)),
            ),
            (
                "list(5)",
                "TypeError: 'int' object is not iterable",
                &|| p2w_list_of(int(5)),
            ),
            (
                "x = x + 1, x text",
                "TypeError: expected a number, got 'str'",
                // x keeps its old value, so it is still the caller's.
                &|| borrowed(s("a"), &|x| p2w_add_assign(x, int(1))),
            ),
            ("x += 5, x a list", "", &|| {
                borrowed(list(&[s("a")]), &|x| p2w_iadd_assign(x, int(5)))
            }),
            (
                "x = x[::0]",
                "ValueError: slice step cannot be zero",
                &|| borrowed(s("abc"), &|x| p2w_slice_assign(x, V_NONE, V_NONE, int(0))),
            ),
            ("next(iter([]))", "StopIteration", &|| {
                borrowed(p2w_list_new(), &|l| {
                    borrowed(p2w_iter(l), &|it| p2w_next(it, V_NONE, 0))
                })
            }),
            (
                "a, b = [1]",
                "ValueError: wrong number of values to unpack",
                &|| {
                    borrowed(list(&[s("a")]), &|l| {
                        p2w_unpack_check(l, 2);
                        0
                    })
                },
            ),
            ("raise ValueError('no')", "ValueError: no", &|| {
                borrowed(s("ValueError"), &|c| {
                    borrowed(s("no"), &|w| {
                        p2w_raise(c, w);
                        0
                    })
                })
            }),
        ];
        let mut wrong = std::vec::Vec::new();
        for (what, words, fail) in cases {
            let before = p2w_live();
            let r = fail();
            let said = unsafe { (*core::ptr::addr_of!(CURRENT)).as_ref() }.map(|e| {
                let mut b = std::vec::Vec::new();
                write_error(e, &mut |c| b.push(c));
                std::string::String::from_utf8(b).unwrap()
            });
            clear_error();
            let leaked = p2w_live() - before;
            let right = said
                .as_deref()
                .is_some_and(|x| words.is_empty() || x == *words);
            if r != 0 || !right || leaked != 0 {
                wrong.push(std::format!(
                    "{what}: returned {r}, {said:?}, {leaked:+} objects"
                ));
            }
        }
        unsafe { CATCHING = 0 };
        assert!(wrong.is_empty(), "\n{}", wrong.join("\n"));
    }

    /// strip(chars) and the justify family count CODE POINTS: a multi-byte
    /// fill or strip character is one character, never its bytes.
    #[test]
    fn strip_chars_and_justify_count_characters() {
        let _g = heap_guard();
        let s = |t: &str| unsafe { p2w_str(t.as_ptr(), t.len() as i32) };
        let check = |v: R<Value>, want: &str| {
            let v = v.expect("no error");
            assert_eq!(str_as_str(v), want);
            p2w_release(v);
        };
        let (x, set) = (s("ññxñ"), s("ñ"));
        check(str_strip_chars(x, set, true, true), "x");
        check(str_strip_chars(x, set, false, true), "ññx");
        check(str_strip_chars(x, V_NONE, true, true), "ññxñ");
        let (e, fill) = (s("é"), s("ñ"));
        check(str_just(e, p2w_int(4), fill, 2), "ñéññ");
        check(str_just(e, p2w_int(3), fill, 1), "ññé");
        check(str_just(e, p2w_int(1), fill, 0), "é");
        let ab = s("ab");
        check(str_just(ab, p2w_int(5), V_NONE, 2), "  ab ");
        for v in [x, set, e, fill, ab] {
            p2w_release(v);
        }
    }

    #[test]
    fn isinstance_builtin_follows_cpython() {
        let _g = heap_guard();
        // Kind codes: 1 int, 2 float, 3 str, 4 bool, 5 list, 6 tuple, 7 set, 8 dict.
        let small = p2w_int(3);
        let big = p2w_int(i32::MAX); // a boxed int is still an int
        let f = p2w_float(2.5);
        let s = unsafe { p2w_str(b"hi".as_ptr(), 2) };
        let (l, t, st, d, ia) = (
            p2w_list_new(),
            p2w_tuple_new(),
            p2w_set_new(),
            p2w_dict_new(),
            p2w_iarray_new(),
        );
        let yes = |v: Value, k: i32| p2w_isinstance_builtin(v, k) == 1;
        assert!(yes(small, 1) && yes(big, 1) && !yes(small, 2) && !yes(small, 4));
        assert!(yes(V_TRUE, 1) && yes(V_FALSE, 4) && !yes(V_NONE, 1));
        assert!(yes(f, 2) && !yes(f, 1));
        assert!(yes(s, 3) && !yes(s, 5));
        assert!(yes(l, 5) && yes(ia, 5) && !yes(l, 6));
        assert!(yes(t, 6) && yes(st, 7) && yes(d, 8) && !yes(d, 7));
        assert!(!yes(small, 0) && !yes(small, 9));
        for v in [big, f, s, l, t, st, d, ia] {
            p2w_release(v);
        }
    }

    #[test]
    fn write_float_matches_cpython_repr() {
        // Same expectations as rust_p2w::floatfmt (kept in step by hand).
        let cases = [
            (0.0, "0.0"),
            (-0.0, "-0.0"),
            (3.0, "3.0"),
            (1.5, "1.5"),
            (-2.25, "-2.25"),
            (0.1, "0.1"),
            (1234567.891, "1234567.891"),
            (0.0001, "0.0001"),
            (0.00001, "1e-05"),
            (1e16, "1e+16"),
            (1e15, "1000000000000000.0"),
            (1.5e20, "1.5e+20"),
            (1e-10, "1e-10"),
            (123.456, "123.456"),
            (f64::from_bits(4828691857781456042), "667082108456853.2"), // tie -> even
        ];
        for (v, want) in cases {
            assert_eq!(fmt_float(v), want, "{v:?}");
        }
    }

    // Satisfy the linker for the test binary (p2w_print references p2w_putc).
    #[unsafe(no_mangle)]
    extern "C" fn p2w_putc(_c: u8) {}

    // ...and the random seed (42, the deterministic-test convention).
    #[unsafe(no_mangle)]
    extern "C" fn p2w_host_seed() -> i32 {
        42
    }

    // ...and p2w_input references p2w_getc (immediate end-of-input in tests).
    #[unsafe(no_mangle)]
    extern "C" fn p2w_getc() -> i32 {
        -1
    }

    // ...and object printing references the module-generated p2w_obj_repr.
    #[unsafe(no_mangle)]
    extern "C" fn p2w_obj_repr(_v: Value) -> Value {
        str_alloc(b"<object>")
    }

    // ...and repr() of an instance references the module-generated
    // p2w_obj_repr_r.
    #[unsafe(no_mangle)]
    extern "C" fn p2w_obj_repr_r(_v: Value) -> Value {
        str_alloc(b"<object>")
    }

    // ...and float() of an instance references the module-generated
    // p2w_obj_float (0 = no __float__; no instances in unit tests).
    #[unsafe(no_mangle)]
    extern "C" fn p2w_obj_float(_v: Value) -> Value {
        0
    }

    // ...and the operator hooks reference the module-generated p2w_obj_op
    // (never called in unit tests — no instances are built through ops).
    #[unsafe(no_mangle)]
    extern "C" fn p2w_obj_op(_op: i32, _a: Value, _b: Value) -> Value {
        panic!("p2w_obj_op is module-generated; unit tests must not reach it");
    }

    // ...and slicing an instance asks the module for a `slice` (no
    // instances in unit tests: answer "no slice class").
    #[unsafe(no_mangle)]
    extern "C" fn p2w_make_slice(_a: Value, _b: Value, _c: Value) -> Value {
        0
    }

    // ...and iterating an instance asks the module (no instances in unit
    // tests: "no such method").
    #[unsafe(no_mangle)]
    extern "C" fn p2w_obj_iterop(_op: i32, _o: Value) -> Value {
        0
    }

    // ...and item assignment on an instance references the module-generated
    // p2w_obj_setitem (no instances in unit tests: none has the method).
    #[unsafe(no_mangle)]
    extern "C" fn p2w_obj_setitem(_o: Value, _k: Value, _v: Value) -> i32 {
        0
    }

    // ...and attribute misses reference the module-generated p2w_classvar.
    #[unsafe(no_mangle)]
    extern "C" fn p2w_classvar(_obj: Value, _name: Value) -> Value {
        panic!("p2w runtime trap: this object has no attribute with that name");
    }

    // ...and the slot table: attribute id N is slot N in every class here.
    #[unsafe(no_mangle)]
    extern "C" fn p2w_slot_of(_class_id: i32, attr_id: i32) -> i32 {
        attr_id
    }

    // File capability stubs: one fixed fake read-mode file ("data.txt",
    // handle 0, content "one\ntwo") and one fake write-mode handle (1,
    // whatever name/mode — its writes land in FILE_WRITE_BUF, inspectable
    // after the call). Real enough to test p2w_open/p2w_method0/1's file
    // branches directly, not just satisfy the linker.
    static FILE_CURSOR: std::sync::Mutex<usize> = std::sync::Mutex::new(0);
    static FILE_WRITE_BUF: std::sync::Mutex<std::vec::Vec<u8>> =
        std::sync::Mutex::new(std::vec::Vec::new());
    const FILE_LINES: [&[u8]; 2] = [b"one\n", b"two"];

    #[unsafe(no_mangle)]
    extern "C" fn p2w_host_file_open(
        name_ptr: *const u8,
        name_len: i32,
        mode_ptr: *const u8,
        mode_len: i32,
    ) -> i32 {
        let name = unsafe {
            core::str::from_utf8_unchecked(core::slice::from_raw_parts(name_ptr, name_len as usize))
        };
        let mode = unsafe {
            core::str::from_utf8_unchecked(core::slice::from_raw_parts(mode_ptr, mode_len as usize))
        };
        match (name, mode) {
            ("data.txt", "r") => {
                *FILE_CURSOR.lock().unwrap() = 0;
                0
            }
            (_, "w") => {
                FILE_WRITE_BUF.lock().unwrap().clear();
                1
            }
            _ => -1,
        }
    }

    #[unsafe(no_mangle)]
    extern "C" fn p2w_host_file_readline(handle: i32) -> Value {
        let mut cursor = FILE_CURSOR.lock().unwrap();
        if handle == 0 && *cursor < FILE_LINES.len() {
            let line = FILE_LINES[*cursor];
            *cursor += 1;
            str_alloc(line)
        } else {
            str_alloc(b"")
        }
    }

    #[unsafe(no_mangle)]
    extern "C" fn p2w_host_file_read(handle: i32) -> Value {
        if handle != 0 {
            return str_alloc(b"");
        }
        let mut cursor = FILE_CURSOR.lock().unwrap();
        let mut rest = std::vec::Vec::new();
        for l in &FILE_LINES[(*cursor).min(FILE_LINES.len())..] {
            rest.extend_from_slice(l);
        }
        *cursor = FILE_LINES.len();
        str_alloc(&rest)
    }

    #[unsafe(no_mangle)]
    extern "C" fn p2w_host_file_write(handle: i32, text_ptr: *const u8, text_len: i32) {
        if handle == 1 {
            let bytes = unsafe { core::slice::from_raw_parts(text_ptr, text_len as usize) };
            FILE_WRITE_BUF.lock().unwrap().extend_from_slice(bytes);
        }
    }

    #[unsafe(no_mangle)]
    extern "C" fn p2w_host_file_close(_handle: i32) {}

    // The heap is one shared `static mut`, but `cargo test` runs tests in
    // parallel — so heap-touching tests serialize on this lock (and reset the
    // arena under it). Tests using only inline ints/bools/None don't need it.
    static HEAP_LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());
    fn heap_guard() -> std::sync::MutexGuard<'static, ()> {
        let g = HEAP_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        heap_reset();
        g
    }

    fn str_val(s: &str) -> Value {
        str_alloc(s.as_bytes())
    }

    /// Drive a for-each iterator to completion, collecting integer elements.
    fn collect_ints(c: Value) -> Vec<i64> {
        let it = p2w_iter(c);
        let mut out = Vec::new();
        while p2w_iter_has(it) {
            out.push(as_int(p2w_iter_next(it)));
        }
        out
    }

    fn shown(v: Value) -> String {
        let mut s = Vec::new();
        write_value(v, &mut |c| s.push(c)).expect("no error");
        String::from_utf8(s).unwrap()
    }

    /// Whole-number arithmetic is 32-bit and must FAIL LOUDLY outside it. It
    /// used to wrap via `make_int`, so `1000000 * 1000000` quietly produced
    /// -727379968 — the same wrong answer the WASM backend used to give.
    // These call `numeric` rather than p2w_mul/p2w_add because a panic cannot
    // unwind out of an `extern "C"` function — it aborts, which `should_panic`
    // cannot catch. `numeric` is the choke point every whole-number `+`, `-`
    // and `*` passes through, so it is the right thing to pin anyway.
    /// Exhaustion must FAIL LOUDLY. `alloc` used to return 0, which most
    /// callers never checked — the zero offset then aliased the heap head,
    /// so big programs hung or corrupted instead of reporting (observed
    /// live as the wasm32 bench hang; the leading suspect for the
    /// spectralnorm anomaly). The next heap_guard() resets the arena.
    #[test]
    #[should_panic(expected = "out of memory")]
    fn arena_exhaustion_traps_instead_of_returning_zero() {
        let _g = heap_guard();
        loop {
            alloc(4096);
        }
    }

    #[test]
    #[should_panic(expected = "outside the range of whole numbers")]
    fn multiplication_past_the_int_range_traps() {
        let _g = heap_guard();
        let _ = numeric(p2w_int(1_000_000), p2w_int(1_000_000), |x, y| x * y);
    }

    #[test]
    #[should_panic(expected = "outside the range of whole numbers")]
    fn addition_past_the_int_range_traps() {
        let _g = heap_guard();
        let _ = numeric(p2w_int(2_147_483_647), p2w_int(1), |x, y| x + y);
    }

    /// ...but the boundary values themselves are fine.
    #[test]
    fn the_edges_of_the_int_range_still_work() {
        let _g = heap_guard();
        assert_eq!(
            shown(p2w_add(p2w_int(2_147_483_646), p2w_int(1))),
            "2147483647"
        );
        assert_eq!(
            shown(p2w_sub(p2w_int(-2_147_483_647), p2w_int(1))),
            "-2147483648"
        );
    }

    #[test]
    fn ints_round_trip_and_print() {
        let _g = heap_guard();
        assert_eq!(as_int(p2w_int(42)), 42);
        assert_eq!(as_int(p2w_int(-7)), -7);
        assert_eq!(shown(p2w_int(0)), "0");
        assert_eq!(shown(p2w_int(12345)), "12345");
        assert_eq!(shown(p2w_int(-9876)), "-9876");
    }

    #[test]
    fn arithmetic_matches_python_for_ints() {
        let _g = heap_guard();
        assert_eq!(as_int(p2w_add(p2w_int(2), p2w_int(3))), 5);
        assert_eq!(as_int(p2w_mul(p2w_int(6), p2w_int(7))), 42);
        assert_eq!(as_int(p2w_sub(p2w_int(1), p2w_int(4))), -3);
        // floor division and modulo follow the divisor's sign (Python).
        assert_eq!(as_int(p2w_floordiv(p2w_int(7), p2w_int(2))), 3);
        assert_eq!(as_int(p2w_floordiv(p2w_int(-7), p2w_int(2))), -4);
        assert_eq!(as_int(p2w_mod(p2w_int(-7), p2w_int(3))), 2);
        assert_eq!(as_int(p2w_neg(p2w_int(5))), -5);
    }

    #[test]
    fn bools_none_and_truthiness() {
        let _g = heap_guard();
        assert_eq!(shown(p2w_bool(1)), "True");
        assert_eq!(shown(p2w_bool(0)), "False");
        assert_eq!(shown(p2w_none()), "None");
        assert!(p2w_truthy(p2w_int(3)));
        assert!(!p2w_truthy(p2w_int(0)));
        assert!(p2w_truthy(p2w_bool(1)));
        assert!(!p2w_truthy(p2w_none()));
        // bool acts as int in arithmetic (True + True == 2).
        assert_eq!(as_int(p2w_add(p2w_bool(1), p2w_bool(1))), 2);
    }

    #[test]
    fn comparisons_and_equality() {
        let _g = heap_guard();
        assert_eq!(p2w_lt(p2w_int(1), p2w_int(2)), V_TRUE);
        assert_eq!(p2w_ge(p2w_int(2), p2w_int(2)), V_TRUE);
        assert_eq!(p2w_eq(p2w_int(5), p2w_int(5)), V_TRUE);
        assert_eq!(p2w_ne(p2w_int(5), p2w_int(6)), V_TRUE);
        assert_eq!(p2w_eq(p2w_bool(1), p2w_int(1)), V_TRUE); // True == 1
        assert_eq!(p2w_eq(p2w_none(), p2w_none()), V_TRUE);
        assert_eq!(p2w_eq(p2w_none(), p2w_int(0)), V_FALSE);
        assert_eq!(p2w_not(p2w_int(0)), V_TRUE);
    }

    #[test]
    fn floats_format_like_python() {
        let _g = heap_guard();
        assert_eq!(shown(p2w_float(2.0)), "2.0"); // always a decimal point
        assert_eq!(shown(p2w_float(3.5)), "3.5");
        assert_eq!(shown(p2w_float(0.5)), "0.5");
        assert_eq!(shown(p2w_float(0.1)), "0.1"); // trims float noise
        assert_eq!(shown(p2w_float(-2.75)), "-2.75");
        assert_eq!(shown(p2w_float(123.0)), "123.0");
        // The largest f64 below 1.0 is its own value, not 1.0 (CPython agrees) —
        // the old fixed-point formatter wrongly rounded it up.
        assert_eq!(shown(p2w_float(0.9999999999999999)), "0.9999999999999999");
    }

    #[test]
    fn float_arithmetic_and_promotion() {
        let _g = heap_guard();
        // any float operand promotes the result to float
        assert_eq!(shown(p2w_add(p2w_float(1.5), p2w_int(2))), "3.5");
        assert_eq!(shown(p2w_mul(p2w_int(2), p2w_float(2.5))), "5.0");
        assert_eq!(shown(p2w_sub(p2w_float(5.0), p2w_float(1.25))), "3.75");
        assert_eq!(shown(p2w_neg(p2w_float(4.0))), "-4.0");
        // int-only arithmetic stays int
        assert_eq!(shown(p2w_add(p2w_int(2), p2w_int(3))), "5");
    }

    #[test]
    fn true_division_is_always_float() {
        let _g = heap_guard();
        assert_eq!(shown(p2w_div(p2w_int(7), p2w_int(2))), "3.5");
        assert_eq!(shown(p2w_div(p2w_int(4), p2w_int(2))), "2.0"); // exact -> still float
        assert_eq!(shown(p2w_div(p2w_float(1.0), p2w_int(4))), "0.25");
    }

    #[test]
    fn power_keeps_int_when_it_can() {
        let _g = heap_guard();
        assert_eq!(shown(p2w_pow(p2w_int(2), p2w_int(10))), "1024"); // int ** +int = int
        assert_eq!(shown(p2w_pow(p2w_int(2), p2w_int(0))), "1");
        assert_eq!(shown(p2w_pow(p2w_int(2), p2w_int(-1))), "0.5"); // negative exp -> float
        assert_eq!(shown(p2w_pow(p2w_float(2.0), p2w_int(3))), "8.0"); // float base -> float
    }

    #[test]
    fn float_floordiv_mod_compare_eq() {
        let _g = heap_guard();
        assert_eq!(shown(p2w_floordiv(p2w_float(7.0), p2w_int(2))), "3.0");
        assert_eq!(shown(p2w_mod(p2w_float(7.5), p2w_int(2))), "1.5");
        assert_eq!(p2w_lt(p2w_float(1.5), p2w_int(2)), V_TRUE);
        assert_eq!(p2w_ge(p2w_float(2.0), p2w_int(2)), V_TRUE);
        assert_eq!(p2w_eq(p2w_int(1), p2w_float(1.0)), V_TRUE); // cross-type ==
        assert!(p2w_truthy(p2w_float(0.1)));
        assert!(!p2w_truthy(p2w_float(0.0)));
    }

    #[test]
    fn packed_int_array_stores_raw_elements_and_frees_cleanly() {
        let _g = heap_guard();
        let arr = p2w_iarray_new();
        assert_eq!(p2w_live(), 1); // one heap object (the array)
        p2w_iarray_push(arr, 10);
        p2w_iarray_push(arr, 20);
        p2w_iarray_push(arr, -30);
        assert_eq!(as_int(p2w_len(arr)), 3);
        assert_eq!(p2w_iarray_get(arr, 0), 10);
        assert_eq!(p2w_iarray_get(arr, 2), -30);
        assert_eq!(p2w_iarray_get(arr, -1), -30); // Python negative index
        p2w_iarray_set(arr, 1, 99);
        assert_eq!(p2w_iarray_get(arr, 1), 99);
        assert_eq!(shown(arr), "[10, 99, -30]");
        // Raw elements carry no refcount; release frees the object + buffer only.
        p2w_release(arr);
        assert_eq!(p2w_live(), 0);
    }

    #[test]
    fn unique_reflects_refcount() {
        let _g = heap_guard();
        let a = str_val("hi");
        assert!(p2w_unique(a)); // rc == 1
        rc_inc(a as usize); // share it
        assert!(!p2w_unique(a)); // rc == 2
        rc_dec(a as usize);
        assert!(p2w_unique(a));
        assert!(!p2w_unique(make_int(5))); // inline values are never "unique"
        p2w_release(a);
    }

    #[test]
    fn packed_float_array_stores_raw_doubles() {
        let _g = heap_guard();
        let arr = p2w_farray_new();
        p2w_farray_push(arr, 1.5);
        p2w_farray_push(arr, 2.0);
        p2w_farray_push(arr, -0.25);
        assert_eq!(as_int(p2w_len(arr)), 3);
        assert_eq!(p2w_farray_get(arr, 0), 1.5);
        assert_eq!(p2w_farray_get(arr, -1), -0.25); // negative index
        p2w_farray_set(arr, 1, 9.5);
        assert_eq!(p2w_farray_get(arr, 1), 9.5);
        assert_eq!(shown(arr), "[1.5, 9.5, -0.25]");
        p2w_release(arr);
        assert_eq!(p2w_live(), 0);
    }

    #[test]
    fn large_ints_box_on_the_heap_and_round_trip() {
        let _g = heap_guard();
        // Inside the inline range: stays an immediate, no heap object.
        let small = make_int(1000);
        assert!(is_int(small) && !is_heap(small));
        assert_eq!(as_int(small), 1000);
        // Outside ±2^29: heap-boxed full i32, no truncation (the old bug).
        let big = make_int(2_000_000_000);
        assert!(
            is_int(big) && is_heap(big),
            "large int should be heap-boxed"
        );
        assert_eq!(as_int(big), 2_000_000_000);
        let neg = make_int(-2_000_000_000);
        assert!(is_heap(neg));
        assert_eq!(as_int(neg), -2_000_000_000);
        // Arithmetic round-trips through the heap box.
        let sum = p2w_add(big, make_int(7));
        assert_eq!(as_int(sum), 2_000_000_007);
        // Heap ints are real refcounted objects; releasing frees them.
        p2w_release(big);
        p2w_release(neg);
        p2w_release(sum);
        assert_eq!(p2w_live(), 0);
    }

    #[test]
    fn live_count_tracks_births_and_frees() {
        let _g = heap_guard(); // resets the arena AND LIVE
        assert_eq!(p2w_live(), 0);
        let s = str_val("hello");
        assert_eq!(p2w_live(), 1);
        let xs = p2w_list_new();
        assert_eq!(p2w_live(), 2);
        p2w_list_append(xs, s); // transfers s into the list
        p2w_release(xs); // frees the list AND its string child
        assert_eq!(
            p2w_live(),
            0,
            "releasing a container must free its children"
        );
    }

    /// A packed int array reached by generic code becomes an ordinary list
    /// in place: same object, same elements, and the packed accessors keep
    /// working on it (what a `list[int]` name does after an alias changed
    /// the list).
    /// `collect_ints` without the leak: releases its iterator (which holds
    /// a reference to the list), so a test can then count live objects.
    fn ints_released(c: Value) -> Vec<i64> {
        let it = p2w_iter(c);
        let mut out = Vec::new();
        while p2w_iter_has(it) {
            out.push(as_int(p2w_iter_next(it)));
        }
        p2w_release(it);
        out
    }

    #[test]
    fn demoted_int_array_is_the_same_list() {
        let _g = heap_guard();
        let xs = p2w_iarray_new();
        for x in [5, -3, 1 << 20] {
            p2w_iarray_push(xs, x);
        }
        let ys = unsafe { p2w_method1(xs, "append".as_ptr(), 6, p2w_int(9)) };
        assert_eq!(ys, V_NONE);
        assert_eq!(obj_tag(xs), T_LIST, "generic append demotes in place");
        assert_eq!(ints_released(xs), vec![5, -3, 1 << 20, 9]);
        // The packed accessors read, write and append the boxed list.
        assert_eq!(p2w_iarray_get(xs, -1), 9);
        p2w_iarray_set(xs, 0, 40);
        p2w_iarray_push(xs, 7);
        assert_eq!(ints_released(xs), vec![40, -3, 1 << 20, 9, 7]);
        heap_check();
        p2w_release(xs);
        assert_eq!(p2w_live(), 0);
    }

    /// A float array demotes by rewriting its 8-byte slots as 4-byte boxed
    /// values, front to back, in the same buffer. Every float survives and
    /// every box is freed with the list.
    #[test]
    fn demoted_float_array_keeps_every_value() {
        let _g = heap_guard();
        let xs = p2w_farray_new();
        let vals = [1.5, -0.25, 1e300, 3.0, 0.1];
        for x in vals {
            p2w_farray_push(xs, x);
        }
        demote(xs);
        assert_eq!(obj_tag(xs), T_LIST);
        for (i, &x) in vals.iter().enumerate() {
            assert_eq!(as_f64(list_get(xs as usize, i)), x);
            assert_eq!(p2w_farray_get(xs, i as i32), x);
        }
        p2w_farray_set(xs, 1, 2.5);
        p2w_farray_push(xs, 4.5);
        assert_eq!(p2w_farray_get(xs, 1), 2.5);
        assert_eq!(p2w_farray_get(xs, -1), 4.5);
        heap_check();
        p2w_release(xs);
        assert_eq!(p2w_live(), 0, "the boxed floats are freed with the list");
    }

    /// `+=` on a shared list extends it in place (both entry points), and
    /// `xs += xs` doubles it once; plain `+` on the same list copies.
    #[test]
    fn iadd_extends_a_shared_list_in_place() {
        let _g = heap_guard();
        let xs = p2w_list_new();
        p2w_list_append(xs, p2w_int(1));
        p2w_retain(xs); // a second name for the list
        let tail = p2w_list_new();
        p2w_list_append(tail, p2w_int(2));
        let r = p2w_iadd(xs, tail); // borrows both, returns xs retained
        assert_eq!(r, xs, "the same list, not a copy");
        p2w_release(r);
        let r = p2w_iadd_assign(xs, xs); // consumes one ref, hands it back
        assert_eq!(r, xs);
        assert_eq!(ints_released(xs), vec![1, 2, 1, 2]);
        let copy = p2w_add(xs, tail);
        assert_ne!(copy, xs, "plain + builds a new list");
        assert_eq!(ints_released(xs), vec![1, 2, 1, 2]);
        heap_check();
        for v in [copy, tail, xs, xs] {
            p2w_release(v);
        }
        assert_eq!(p2w_live(), 0);
    }

    /// `s |= t` and `xs *= 2` on shared containers: the left object takes
    /// the result's contents (headers swapped, nothing copied) and is the
    /// answer; a number on the left just gets the result.
    #[test]
    fn inplace_swaps_the_result_into_the_left_container() {
        let _g = heap_guard();
        let s = p2w_set_new();
        p2w_set_add(s, p2w_int(1));
        p2w_retain(s); // a second name for the set
        let t = p2w_set_new();
        p2w_set_add(t, p2w_int(2));
        let r = p2w_inplace(s, p2w_bor(s, t));
        assert_eq!(r, s, "the same set");
        assert_eq!(as_int(p2w_len(s)), 2);
        p2w_release(r);
        let xs = p2w_list_new();
        p2w_list_append(xs, p2w_int(7));
        let r = p2w_inplace(xs, p2w_mul(xs, p2w_int(3)));
        assert_eq!(r, xs);
        assert_eq!(ints_released(xs), vec![7, 7, 7]);
        p2w_release(r);
        assert_eq!(as_int(p2w_inplace(p2w_int(5), p2w_int(9))), 9);
        heap_check();
        for v in [t, s, s, xs] {
            p2w_release(v);
        }
        assert_eq!(p2w_live(), 0);
    }

    #[test]
    fn list_clear_and_remove_release_what_they_drop() {
        let _g = heap_guard();
        let xs = p2w_list_new();
        for n in [1, 2, 1] {
            let inner = p2w_list_new();
            p2w_list_append(inner, p2w_int(n));
            p2w_list_append(xs, inner);
        }
        // remove([1]): the first element EQUAL to it goes (a different
        // object), and remove consumes its argument.
        let probe = p2w_list_new();
        p2w_list_append(probe, p2w_int(1));
        unsafe { p2w_method1(xs, "remove".as_ptr(), 6, probe) };
        assert_eq!(as_int(p2w_len(xs)), 2);
        unsafe { p2w_method0(xs, "clear".as_ptr(), 5) };
        assert_eq!(as_int(p2w_len(xs)), 0);
        heap_check();
        p2w_release(xs);
        assert_eq!(p2w_live(), 0);
    }

    #[test]
    fn dict_union_copies_and_in_place_union_changes_the_left() {
        let _g = heap_guard();
        let d = p2w_dict_new();
        p2w_setindex(d, p2w_int(1), p2w_int(10));
        p2w_retain(d); // a second name for d
        let e = p2w_dict_new();
        p2w_setindex(e, p2w_int(1), p2w_int(99));
        p2w_setindex(e, p2w_int(2), p2w_int(20));
        let merged = p2w_bor(d, e);
        assert_eq!(as_int(p2w_len(merged)), 2);
        assert_eq!(
            as_int(p2w_index(merged, p2w_int(1))),
            99,
            "b wins a shared key"
        );
        assert_eq!(as_int(p2w_len(d)), 1, "`|` leaves the left dict alone");
        let r = p2w_inplace(d, merged);
        assert_eq!(r, d, "`|=` is the same dict");
        assert_eq!(as_int(p2w_len(d)), 2);
        p2w_release(r);
        heap_check();
        for v in [e, d, d] {
            p2w_release(v);
        }
        assert_eq!(p2w_live(), 0);
    }

    #[test]
    fn can_reuse_checks_tag_uniqueness_and_length() {
        let _g = heap_guard();
        let xs = p2w_list_new();
        p2w_list_append(xs, p2w_int(1));
        p2w_list_append(xs, p2w_int(2));
        assert!(p2w_can_reuse_list(xs, 2));
        assert!(!p2w_can_reuse_list(xs, 3), "length must match exactly");
        assert!(
            !p2w_can_reuse_iarray(xs, 2),
            "tag must match (list != iarray)"
        );
        // A string is heap + unique but the wrong tag — the Boxed-slot hazard.
        let s = str_val("ab");
        assert!(!p2w_can_reuse_list(s, 2));
        // Aliased (rc 2) — never reusable.
        p2w_retain(xs);
        assert!(!p2w_can_reuse_list(xs, 2));
        p2w_release(xs);
        assert!(p2w_can_reuse_list(xs, 2), "back to unique");
        // Inline values are never reusable.
        assert!(!p2w_can_reuse_list(p2w_int(7), 1));
        p2w_release(s);
        p2w_release(xs);
    }

    #[test]
    fn add_assign_grows_strings_in_place_and_falls_back() {
        let _g = heap_guard();
        // In place: "ab"'s block has alignment spare — a 2-byte append fits.
        let s = str_val("ab");
        let suffix = str_val("cd");
        let live_before = p2w_live();
        let r = p2w_add_assign(s, suffix);
        assert_eq!(r, s, "unique append with capacity reuses the same block");
        assert_eq!(shown(r), "abcd");
        assert_eq!(p2w_live(), live_before, "no new object");
        // Grow: a big suffix forces a slack realloc; old is consumed.
        let big = str_val("efghijklmnop");
        let live_before = p2w_live();
        let r2 = p2w_add_assign(r, big);
        assert_ne!(r2, r, "grow reallocates");
        assert_eq!(shown(r2), "abcdefghijklmnop");
        assert_eq!(p2w_live(), live_before, "+1 new, -1 consumed old");
        // ...and the slack means the NEXT append is in place again.
        let more = str_val("qr");
        let r3 = p2w_add_assign(r2, more);
        assert_eq!(r3, r2, "slack absorbs the next append");
        assert_eq!(shown(r3), "abcdefghijklmnopqr");
        // Aliased: rc 2 -> copy path; the alias keeps the original bytes.
        p2w_retain(r3); // simulate a second binding
        let tail = str_val("!!");
        let r4 = p2w_add_assign(r3, tail);
        assert_ne!(r4, r3);
        assert_eq!(shown(r4), "abcdefghijklmnopqr!!");
        assert_eq!(shown(r3), "abcdefghijklmnopqr", "alias untouched");
        // Self-append (a == b at rc 1) must copy, not smear.
        let z = str_val("xy");
        let r5 = p2w_add_assign(z, z);
        assert_eq!(shown(r5), "xyxy");
        // Numeric fallback: consumed old is an inline no-op.
        assert_eq!(p2w_add_assign(p2w_int(2), p2w_int(3)), p2w_int(5));
        p2w_release(r3);
        p2w_release(r4);
        p2w_release(r5);
        p2w_release(tail);
        p2w_release(more);
        p2w_release(suffix);
        p2w_release(str_val("")); // keep the guard's balance obvious
    }

    #[test]
    fn add_assign_extends_unique_lists_in_place() {
        let _g = heap_guard();
        let xs = p2w_list_new();
        p2w_list_append(xs, p2w_int(1));
        let ys = p2w_list_new();
        p2w_list_append(ys, p2w_int(2));
        p2w_list_append(ys, p2w_int(3));
        let r = p2w_add_assign(xs, ys);
        assert_eq!(r, xs, "unique list extends in place");
        assert_eq!(shown(r), "[1, 2, 3]");
        assert_eq!(shown(ys), "[2, 3]", "b is borrowed, untouched");
        p2w_release(r);
        p2w_release(ys);
        assert_eq!(p2w_live(), 0);
    }

    #[test]
    fn objects_hold_attrs_and_release_them() {
        let _g = heap_guard();
        let obj = p2w_obj_new(3, 2, 2);
        // Float fields sit after the value slots and hold raw floats.
        p2w_fslot_set(obj, 1, 2.5);
        assert_eq!(p2w_fslot_get(obj, 1), 2.5);
        p2w_fslot_set(obj, 0, f64::NAN); // an ordinary NaN is a value
        assert!(p2w_fslot_get(obj, 0).is_nan());
        assert_eq!(p2w_class_id(obj), 3);
        assert_eq!(p2w_class_id(p2w_int(5)), -1, "non-objects are -1");
        // A known slot: set TRANSFERS the value in, peek returns an owned
        // one, or 0 for a slot never set.
        assert_eq!(p2w_slot_peek(obj, 1), 0);
        p2w_slot_set(obj, 0, str_val("Rex"));
        let v = p2w_slot_peek(obj, 0);
        assert_eq!(shown(v), "Rex");
        p2w_release(v);
        // Overwrite releases the replaced value.
        p2w_slot_set(obj, 0, str_val("Fido"));
        let v2 = p2w_slot_peek(obj, 0);
        assert_eq!(shown(v2), "Fido");
        p2w_release(v2);
        // Through the attribute id (the test table maps id N to slot N).
        p2w_setattr(obj, 1, str_val("good"));
        let k = str_val("unused");
        let v3 = p2w_getattr(obj, 1, k);
        assert_eq!(shown(v3), "good");
        p2w_release(v3);
        p2w_release(k);
        // Releasing the instance releases every set slot.
        p2w_release(obj);
        assert_eq!(p2w_live(), 0);
    }

    #[test]
    fn slice_assign_compacts_unique_strings_in_place() {
        let _g = heap_guard();
        // s = s[1:] — the peel loop's step: same block, bytes shifted down.
        let s = str_val("abcdef");
        let live_before = p2w_live();
        let r = p2w_slice_assign(s, p2w_int(1), V_NONE, V_NONE);
        assert_eq!(r, s, "unique string slices in place");
        assert_eq!(shown(r), "bcdef");
        assert_eq!(p2w_live(), live_before, "no new object");
        // A step-2 slice compacts in place too.
        let r2 = p2w_slice_assign(r, V_NONE, V_NONE, p2w_int(2));
        assert_eq!(r2, r, "step >= 1 stays in place");
        assert_eq!(shown(r2), "bdf");
        // An empty result is a zero-length string in the same block.
        let r3 = p2w_slice_assign(r2, p2w_int(9), V_NONE, V_NONE);
        assert_eq!(r3, r2);
        assert_eq!(shown(r3), "");
        p2w_release(r3);
        assert_eq!(p2w_live(), 0);
    }

    #[test]
    fn slice_assign_keeps_taken_list_elements_and_releases_dropped() {
        let _g = heap_guard();
        // Heap elements so a leaked drop would show up in `live`.
        let xs = p2w_list_new();
        p2w_list_append(xs, str_val("a"));
        p2w_list_append(xs, str_val("b"));
        p2w_list_append(xs, str_val("c"));
        p2w_list_append(xs, str_val("d"));
        let live_before = p2w_live();
        let r = p2w_slice_assign(xs, p2w_int(1), p2w_int(3), V_NONE);
        assert_eq!(r, xs, "unique list slices in place");
        assert_eq!(shown(r), "['b', 'c']");
        assert_eq!(p2w_live(), live_before - 2, "dropped elements released");
        p2w_release(r);
        assert_eq!(p2w_live(), 0);
    }

    #[test]
    fn slice_assign_falls_back_when_shared_or_reversed() {
        let _g = heap_guard();
        // Shared: rc 2 — the alias must keep the original bytes.
        let s = str_val("hello");
        p2w_retain(s); // simulate a second binding
        let r = p2w_slice_assign(s, p2w_int(1), V_NONE, V_NONE);
        assert_ne!(r, s, "shared value copies");
        assert_eq!(shown(r), "ello");
        assert_eq!(shown(s), "hello", "alias untouched");
        p2w_release(r);
        p2w_release(s);
        // Reversal (step < 0) can't compact forward — fresh string, old consumed.
        let t = str_val("abc");
        let rev = p2w_slice_assign(t, V_NONE, V_NONE, p2w_int(-1));
        assert_eq!(shown(rev), "cba");
        p2w_release(rev);
        assert_eq!(p2w_live(), 0);
    }

    #[test]
    fn peak_tracks_the_high_water_mark() {
        let _g = heap_guard();
        assert_eq!(p2w_peak(), 0);
        let a = str_val("one");
        let b = str_val("two");
        assert_eq!(p2w_peak(), 2);
        p2w_release(a);
        p2w_release(b);
        // Peak stays at the high-water mark even after everything is freed...
        assert_eq!(p2w_live(), 0);
        assert_eq!(p2w_peak(), 2);
        // ...and a lone later allocation doesn't raise it.
        let c = str_val("three");
        assert_eq!(p2w_peak(), 2);
        p2w_release(c);
    }

    #[test]
    fn freed_neighbours_merge_and_serve_a_larger_request() {
        let _g = heap_guard();
        // Three adjacent blocks of different sizes, a guard above them.
        let a = alloc(20);
        let b = alloc(44);
        let c = alloc(12);
        let guard = alloc(8);
        dealloc(a);
        dealloc(c);
        dealloc(b); // merges with both neighbours
        heap_check();
        // One request bigger than any of the three fits where they were.
        let big = alloc(20 + 44 + 12);
        assert_eq!(big, a, "the merged block is reused");
        assert!(big + 76 <= guard - 4, "and stays below the guard");
        heap_check();
    }

    #[test]
    fn freeing_the_top_block_returns_memory_to_the_arena() {
        let _g = heap_guard();
        let start = unsafe { CURSOR };
        let a = alloc(40);
        let b = alloc(40);
        dealloc(a); // a free block below b
        dealloc(b); // b merges with a and both go back
        assert_eq!(unsafe { CURSOR }, start);
        assert_eq!(unsafe { FREELIST }, 0);
        heap_check();
    }

    #[test]
    fn a_large_free_block_is_split_for_a_small_request() {
        let _g = heap_guard();
        let a = alloc(200);
        let _guard = alloc(8);
        dealloc(a);
        let small = alloc(8);
        assert_eq!(small, a, "first fit takes the front of the block");
        heap_check();
        // The remainder is still free and serves the next request.
        let rest = alloc(150);
        assert!(rest > small && rest + 150 <= a + 200);
        heap_check();
    }

    #[test]
    fn random_alloc_and_free_keep_the_heap_consistent() {
        let _g = heap_guard();
        // Deterministic xorshift; each live block is filled with a pattern
        // derived from its offset, checked before it is freed.
        let mut seed: u32 = 0x9e37_79b9;
        let mut rnd = move || {
            seed ^= seed << 13;
            seed ^= seed >> 17;
            seed ^= seed << 5;
            seed
        };
        let mut live: Vec<(usize, usize)> = Vec::new();
        // Miri interprets every byte write; fewer steps keep it to seconds.
        let steps = if cfg!(miri) { 1_500 } else { 20_000 };
        for step in 0..steps {
            let r = rnd();
            if live.len() < 60 && (live.is_empty() || r % 3 != 0) {
                let n = [4, 8, 12, 16, 20, 40, 100, 300, 900][(r >> 8) as usize % 9];
                let p = alloc(n);
                for i in 0..n {
                    wr_byte(p + i, (p + i) as u8 ^ 0x5a);
                }
                live.push((p, n));
            } else {
                let (p, n) = live.swap_remove((r >> 8) as usize % live.len());
                for i in 0..n {
                    assert_eq!(rd_byte(p + i), (p + i) as u8 ^ 0x5a, "payload disturbed");
                }
                dealloc(p);
            }
            if step % 97 == 0 {
                heap_check();
            }
        }
        for (p, _) in live.drain(..) {
            dealloc(p);
        }
        heap_check();
        assert_eq!(unsafe { CURSOR }, 4, "everything freed: the heap is empty");
    }

    #[test]
    fn floats_print_inside_containers_and_release() {
        let _g = heap_guard();
        let xs = p2w_list_new();
        p2w_list_append(xs, p2w_float(1.5));
        p2w_list_append(xs, p2w_int(2));
        assert_eq!(shown(xs), "[1.5, 2]");
        // releasing the list frees the boxed float child too (no leak).
        let before = unsafe { CURSOR };
        p2w_release(xs);
        heap_reset();
        let _ = before; // arena reset reclaims; the release path must not trap
    }

    #[test]
    fn strings_alloc_print_len_index_concat_eq() {
        let _g = heap_guard();
        let hi = str_val("hi");
        assert_eq!(shown(hi), "hi");
        assert_eq!(as_int(p2w_len(hi)), 2);
        // index -> 1-char string
        assert_eq!(shown(p2w_index(hi, p2w_int(0))), "h");
        assert_eq!(shown(p2w_index(hi, p2w_int(-1))), "i");
        // concat
        let ab = p2w_add(str_val("a"), str_val("b"));
        assert_eq!(shown(ab), "ab");
        // equality is by contents, not identity
        assert_eq!(p2w_eq(str_val("hi"), str_val("hi")), V_TRUE);
        assert_eq!(p2w_ne(str_val("hi"), str_val("ho")), V_TRUE);
        // truthiness: empty string is falsy
        assert!(p2w_truthy(str_val("x")));
        assert!(!p2w_truthy(str_val("")));
    }

    #[test]
    fn refcount_release_frees_and_reuses() {
        let _g = heap_guard();
        let a = str_val("abcd"); // some block
        let off_a = a as usize;
        p2w_retain(a); // rc 1 -> 2
        p2w_release(a); // rc 2 -> 1 (still alive)
        assert_eq!(shown(a), "abcd");
        p2w_release(a); // rc 1 -> 0: freed
        // A new same-size allocation reuses the freed block (proves free works).
        let b = str_val("wxyz");
        assert_eq!(b as usize, off_a, "freed block should be reused");
        assert_eq!(shown(b), "wxyz");
    }

    #[test]
    fn inline_values_ignore_retain_release() {
        let _g = heap_guard();
        // retain/release on int/bool/None are safe no-ops.
        let n = p2w_int(7);
        p2w_retain(n);
        p2w_release(n);
        assert_eq!(as_int(n), 7);
        p2w_release(p2w_none());
        p2w_release(p2w_bool(1));
    }

    #[test]
    fn lists_build_index_set_len_print_concat() {
        let _g = heap_guard();
        let xs = p2w_list_new();
        p2w_list_append(xs, p2w_int(1));
        p2w_list_append(xs, p2w_int(2));
        p2w_list_append(xs, p2w_int(3));
        assert_eq!(as_int(p2w_len(xs)), 3);
        assert_eq!(as_int(p2w_index(xs, p2w_int(0))), 1);
        assert_eq!(as_int(p2w_index(xs, p2w_int(-1))), 3); // negative index
        p2w_setindex(xs, p2w_int(1), p2w_int(9));
        assert_eq!(as_int(p2w_index(xs, p2w_int(1))), 9);
        assert_eq!(shown(xs), "[1, 9, 3]");
        // strings inside a list print quoted (repr form)
        let ys = p2w_list_new();
        p2w_list_append(ys, str_val("hi"));
        assert_eq!(shown(ys), "['hi']");
        // concatenation
        assert_eq!(as_int(p2w_len(p2w_add(xs, ys))), 4);
        assert!(p2w_truthy(xs));
        assert!(!p2w_truthy(p2w_list_new())); // empty list is falsy
    }

    #[test]
    fn list_growth_keeps_object_offset_stable() {
        let _g = heap_guard();
        let xs = p2w_list_new();
        let off = xs as usize;
        for i in 0..50 {
            p2w_list_append(xs, p2w_int(i)); // forces several reallocs of the buffer
        }
        assert_eq!(xs as usize, off, "append must not move the list object");
        assert_eq!(as_int(p2w_len(xs)), 50);
        assert_eq!(as_int(p2w_index(xs, p2w_int(49))), 49);
    }

    #[test]
    fn dicts_set_get_update_len_print() {
        let _g = heap_guard();
        let d = p2w_dict_new();
        p2w_setindex(d, str_val("a"), p2w_int(1));
        p2w_setindex(d, str_val("b"), p2w_int(2));
        assert_eq!(as_int(p2w_len(d)), 2);
        assert_eq!(as_int(p2w_index(d, str_val("a"))), 1);
        // updating an existing key doesn't add a pair
        p2w_setindex(d, str_val("a"), p2w_int(9));
        assert_eq!(as_int(p2w_len(d)), 2);
        assert_eq!(as_int(p2w_index(d, str_val("a"))), 9);
        assert_eq!(shown(d), "{'a': 9, 'b': 2}"); // insertion order preserved
    }

    #[test]
    fn dict_update_clear_setdefault_keys_values_items() {
        let _g = heap_guard();
        let d = p2w_dict_new();
        p2w_setindex(d, str_val("a"), p2w_int(1));
        p2w_setindex(d, str_val("b"), p2w_int(2));

        let other = p2w_dict_new();
        p2w_setindex(other, str_val("b"), p2w_int(20));
        p2w_setindex(other, str_val("c"), p2w_int(3));
        // `owned(other)`: the compiler retains a variable's value before
        // handing it to a call as a transferred argument, so `other` stays
        // valid for the caller too — matching that here since the test
        // reuses `other` afterward.
        unsafe { p2w_method1(d, "update".as_ptr(), 6, owned(other)) };
        assert_eq!(shown(d), "{'a': 1, 'b': 20, 'c': 3}");
        // `other` keeps its own pairs (update retains copies, doesn't move).
        assert_eq!(shown(other), "{'b': 20, 'c': 3}");

        assert_eq!(
            shown(unsafe { p2w_method0(d, "keys".as_ptr(), 4) }),
            "['a', 'b', 'c']"
        );
        assert_eq!(
            shown(unsafe { p2w_method0(d, "values".as_ptr(), 6) }),
            "[1, 20, 3]"
        );
        assert_eq!(
            shown(unsafe { p2w_method0(d, "items".as_ptr(), 5) }),
            "[('a', 1), ('b', 20), ('c', 3)]"
        );

        // setdefault: present key returns the existing value, unchanged.
        assert_eq!(
            as_int(unsafe { p2w_method1(d, "setdefault".as_ptr(), 10, str_val("a")) }),
            1
        );
        assert_eq!(as_int(p2w_len(d)), 3);
        // absent key (1-arg form): inserts key=None, returns None.
        assert_eq!(
            unsafe { p2w_method1(d, "setdefault".as_ptr(), 10, str_val("z")) },
            V_NONE
        );
        assert_eq!(p2w_index(d, str_val("z")), V_NONE);
        // absent key (2-arg form): inserts key=default, returns default.
        assert_eq!(
            as_int(unsafe { p2w_method2(d, "setdefault".as_ptr(), 10, str_val("w"), p2w_int(42)) }),
            42
        );
        assert_eq!(as_int(p2w_index(d, str_val("w"))), 42);

        unsafe { p2w_method0(d, "clear".as_ptr(), 5) };
        assert_eq!(as_int(p2w_len(d)), 0);
    }

    #[test]
    fn math_fabs_floor_ceil_trunc() {
        let _g = heap_guard();
        assert_eq!(shown(p2w_math_fabs(p2w_float(-2.5))), "2.5");
        assert_eq!(as_int(p2w_math_floor(p2w_float(2.7))), 2);
        assert_eq!(as_int(p2w_math_floor(p2w_float(-2.7))), -3);
        assert_eq!(as_int(p2w_math_ceil(p2w_float(2.1))), 3);
        assert_eq!(as_int(p2w_math_ceil(p2w_float(-2.1))), -2);
        assert_eq!(as_int(p2w_math_trunc(p2w_float(2.9))), 2);
        assert_eq!(as_int(p2w_math_trunc(p2w_float(-2.9))), -2);
        // floor/ceil/trunc return an INT, not a float — CPython's rule.
        assert!(is_int(p2w_math_floor(p2w_float(2.0))));
    }

    #[test]
    fn for_each_iterates_list_string_dict() {
        let _g = heap_guard();
        let xs = p2w_list_new();
        for i in 1..=3 {
            p2w_list_append(xs, p2w_int(i));
        }
        assert_eq!(collect_ints(xs), vec![1, 2, 3]);

        // string -> characters
        let it = p2w_iter(str_val("ab"));
        let mut s = String::new();
        while p2w_iter_has(it) {
            s.push_str(&shown(p2w_iter_next(it)));
        }
        assert_eq!(s, "ab");

        // dict -> keys, in insertion order
        let d = p2w_dict_new();
        p2w_setindex(d, p2w_int(10), p2w_int(0));
        p2w_setindex(d, p2w_int(20), p2w_int(0));
        assert_eq!(collect_ints(d), vec![10, 20]);
    }

    #[test]
    fn methods_append_and_pop() {
        let _g = heap_guard();
        let xs = p2w_list_new();
        unsafe {
            p2w_method1(xs, "append".as_ptr(), 6, p2w_int(1));
            p2w_method1(xs, "append".as_ptr(), 6, p2w_int(2));
            p2w_method1(xs, "append".as_ptr(), 6, p2w_int(3));
        }
        assert_eq!(as_int(p2w_len(xs)), 3);
        let last = unsafe { p2w_method0(xs, "pop".as_ptr(), 3) };
        assert_eq!(as_int(last), 3);
        assert_eq!(as_int(p2w_len(xs)), 2);
        // pop(0) shifts the tail down
        let first = unsafe { p2w_method1(xs, "pop".as_ptr(), 3, p2w_int(0)) };
        assert_eq!(as_int(first), 1);
        assert_eq!(as_int(p2w_len(xs)), 1);
        assert_eq!(as_int(p2w_index(xs, p2w_int(0))), 2);
    }

    #[test]
    fn list_sort_reverse_extend_insert() {
        let _g = heap_guard();
        let xs = p2w_list_new();
        unsafe {
            p2w_method1(xs, "append".as_ptr(), 6, p2w_int(3));
            p2w_method1(xs, "append".as_ptr(), 6, p2w_int(1));
            p2w_method1(xs, "append".as_ptr(), 6, p2w_int(2));
        }
        unsafe { p2w_method0(xs, "sort".as_ptr(), 4) };
        assert_eq!(shown(xs), "[1, 2, 3]");
        unsafe { p2w_method0(xs, "reverse".as_ptr(), 7) };
        assert_eq!(shown(xs), "[3, 2, 1]");

        let ys = p2w_list_new();
        unsafe {
            p2w_method1(ys, "append".as_ptr(), 6, p2w_int(9));
            p2w_method1(ys, "append".as_ptr(), 6, p2w_int(8));
        }
        unsafe { p2w_method1(xs, "extend".as_ptr(), 6, ys) };
        assert_eq!(shown(xs), "[3, 2, 1, 9, 8]");

        unsafe { p2w_method2(xs, "insert".as_ptr(), 6, p2w_int(0), p2w_int(99)) };
        assert_eq!(shown(xs), "[99, 3, 2, 1, 9, 8]");
        // negative index counts from the end; past the end clamps to append.
        unsafe { p2w_method2(xs, "insert".as_ptr(), 6, p2w_int(-1), p2w_int(7)) };
        assert_eq!(shown(xs), "[99, 3, 2, 1, 9, 7, 8]");
        unsafe { p2w_method2(xs, "insert".as_ptr(), 6, p2w_int(1000), p2w_int(5)) };
        assert_eq!(shown(xs), "[99, 3, 2, 1, 9, 7, 8, 5]");

        // sort() on strings is lexicographic, same comparator as sorted().
        let ss = p2w_list_new();
        unsafe {
            p2w_method1(ss, "append".as_ptr(), 6, str_val("pear"));
            p2w_method1(ss, "append".as_ptr(), 6, str_val("apple"));
        }
        unsafe { p2w_method0(ss, "sort".as_ptr(), 4) };
        assert_eq!(shown(ss), "['apple', 'pear']");
    }

    #[test]
    fn string_case_and_strip_methods() {
        let _g = heap_guard();
        let s = str_val("  Hello World  ");
        assert_eq!(
            shown(unsafe { p2w_method0(s, "strip".as_ptr(), 5) }),
            "Hello World"
        );
        assert_eq!(
            shown(unsafe { p2w_method0(s, "lstrip".as_ptr(), 6) }),
            "Hello World  "
        );
        assert_eq!(
            shown(unsafe { p2w_method0(s, "rstrip".as_ptr(), 6) }),
            "  Hello World"
        );
        let hw = str_val("Hello World");
        assert_eq!(
            shown(unsafe { p2w_method0(hw, "upper".as_ptr(), 5) }),
            "HELLO WORLD"
        );
        assert_eq!(
            shown(unsafe { p2w_method0(hw, "lower".as_ptr(), 5) }),
            "hello world"
        );
        let mixed = str_val("hELLO wORLD");
        assert_eq!(
            shown(unsafe { p2w_method0(mixed, "capitalize".as_ptr(), 10) }),
            "Hello world"
        );
        assert_eq!(
            shown(unsafe { p2w_method0(mixed, "title".as_ptr(), 5) }),
            "Hello World"
        );
        // non-ASCII bytes pass through untouched (UTF-8 continuation/lead
        // bytes are always >= 0x80, never mistaken for an ASCII letter).
        let accented = str_val("café");
        assert_eq!(
            shown(unsafe { p2w_method0(accented, "upper".as_ptr(), 5) }),
            "CAFé"
        );
    }

    #[test]
    fn string_split_and_join() {
        let _g = heap_guard();
        // whitespace split: no args
        let ws = str_val("  a  bb   c  ");
        assert_eq!(
            shown(unsafe { p2w_method0(ws, "split".as_ptr(), 5) }),
            "['a', 'bb', 'c']"
        );
        // split(None) is the same as no args
        assert_eq!(
            shown(unsafe { p2w_method1(ws, "split".as_ptr(), 5, V_NONE) }),
            "['a', 'bb', 'c']"
        );
        // separator split keeps empty tokens
        let csv = str_val("a,,b,");
        assert_eq!(
            shown(unsafe { p2w_method1(csv, "split".as_ptr(), 5, str_val(",")) }),
            "['a', '', 'b', '']"
        );
        // join: sep.join(list)
        let sep = str_val(", ");
        let parts = unsafe { p2w_method0(ws, "split".as_ptr(), 5) }; // ['a','bb','c']
        assert_eq!(
            shown(unsafe { p2w_method1(sep, "join".as_ptr(), 4, parts) }),
            "a, bb, c"
        );
        // join on an empty list is the empty string
        let empty_list = unsafe { p2w_method0(str_val("   "), "split".as_ptr(), 5) };
        assert_eq!(
            shown(unsafe { p2w_method1(sep, "join".as_ptr(), 4, empty_list) }),
            ""
        );
    }

    #[test]
    fn string_find_count_index_startswith_endswith_isdigit_isalpha_zfill_replace() {
        let _g = heap_guard();
        let s = str_val("abcabc");
        assert_eq!(
            as_int(unsafe { p2w_method1(s, "find".as_ptr(), 4, str_val("bc")) }),
            1
        );
        assert_eq!(
            as_int(unsafe { p2w_method1(s, "find".as_ptr(), 4, str_val("zz")) }),
            -1
        );
        // empty needle matches at 0 — CPython's rule.
        assert_eq!(
            as_int(unsafe { p2w_method1(s, "find".as_ptr(), 4, str_val("")) }),
            0
        );
        assert_eq!(
            as_int(unsafe { p2w_method1(s, "count".as_ptr(), 5, str_val("bc")) }),
            2
        );
        assert_eq!(
            as_int(unsafe { p2w_method1(s, "index".as_ptr(), 5, str_val("ca")) }),
            2
        );
        // index() on a list — the SAME dispatch, shared with strings.
        let xs = p2w_list_new();
        unsafe {
            p2w_method1(xs, "append".as_ptr(), 6, p2w_int(1));
            p2w_method1(xs, "append".as_ptr(), 6, p2w_int(2));
            p2w_method1(xs, "append".as_ptr(), 6, p2w_int(3));
        }
        assert_eq!(
            as_int(unsafe { p2w_method1(xs, "index".as_ptr(), 5, p2w_int(3)) }),
            2
        );
        assert_eq!(
            as_int(unsafe { p2w_method1(xs, "count".as_ptr(), 5, p2w_int(2)) }),
            1
        );
        assert_eq!(
            unsafe { p2w_method1(str_val("hello"), "startswith".as_ptr(), 10, str_val("he")) },
            V_TRUE
        );
        assert_eq!(
            unsafe { p2w_method1(str_val("hello"), "endswith".as_ptr(), 8, str_val("lo")) },
            V_TRUE
        );
        assert_eq!(
            unsafe { p2w_method1(str_val("hello"), "endswith".as_ptr(), 8, str_val("he")) },
            V_FALSE
        );
        assert_eq!(
            unsafe { p2w_method0(str_val("123"), "isdigit".as_ptr(), 7) },
            V_TRUE
        );
        assert_eq!(
            unsafe { p2w_method0(str_val("12a"), "isdigit".as_ptr(), 7) },
            V_FALSE
        );
        assert_eq!(
            unsafe { p2w_method0(str_val(""), "isdigit".as_ptr(), 7) },
            V_FALSE
        );
        assert_eq!(
            unsafe { p2w_method0(str_val("abc"), "isalpha".as_ptr(), 7) },
            V_TRUE
        );
        assert_eq!(
            shown(unsafe { p2w_method1(str_val("42"), "zfill".as_ptr(), 5, p2w_int(5)) }),
            "00042"
        );
        assert_eq!(
            shown(unsafe { p2w_method1(str_val("-42"), "zfill".as_ptr(), 5, p2w_int(5)) }),
            "-0042"
        );
        // width <= current length is a no-op.
        assert_eq!(
            shown(unsafe { p2w_method1(str_val("hello"), "zfill".as_ptr(), 5, p2w_int(3)) }),
            "hello"
        );
        assert_eq!(
            shown(unsafe {
                p2w_method2(
                    str_val("abcabc"),
                    "replace".as_ptr(),
                    7,
                    str_val("a"),
                    str_val("XY"),
                )
            }),
            "XYbcXYbc"
        );
        // empty `old` is lenient: unchanged, not CPython's insert-everywhere.
        assert_eq!(
            shown(unsafe {
                p2w_method2(
                    str_val("ab"),
                    "replace".as_ptr(),
                    7,
                    str_val(""),
                    str_val("X"),
                )
            }),
            "ab"
        );
    }

    #[test]
    #[should_panic(expected = "ValueError")]
    fn string_index_of_a_missing_substring_traps() {
        let _g = heap_guard();
        // Call `py_index_of` directly, not through `p2w_method1` — a panic
        // can't unwind out of an `extern "C"` fn (it aborts the process
        // instead), the same reason `p2w_open`'s trap test calls `open_impl`
        // directly.
        let _ = py_index_of(str_val("abc"), str_val("zz"));
    }

    #[test]
    fn file_open_read_write_close_round_trip() {
        let _g = heap_guard();
        // Read mode: the fixed stub file "data.txt" ("one\ntwo").
        let f = p2w_open(str_val("data.txt"), str_val("r"));
        let line1 = unsafe { p2w_method0(f, "readline".as_ptr(), 8) };
        assert_eq!(shown(line1), "one\n");
        p2w_release(line1);
        let rest = unsafe { p2w_method0(f, "read".as_ptr(), 4) };
        assert_eq!(shown(rest), "two");
        p2w_release(rest);
        let closed = unsafe { p2w_method0(f, "close".as_ptr(), 5) };
        assert_eq!(closed, V_NONE);
        p2w_release(f);

        // Write mode: write() returns the character count; the stub records
        // what was written so the round trip is actually checkable.
        let out = p2w_open(str_val("out.txt"), str_val("w"));
        let n = unsafe { p2w_method1(out, "write".as_ptr(), 5, str_val("hi")) };
        assert_eq!(as_int(n), 2);
        p2w_release(out);
        assert_eq!(*FILE_WRITE_BUF.lock().unwrap(), b"hi");
    }

    #[test]
    #[should_panic(expected = "FileNotFoundError")]
    fn file_open_rejects_an_unstaged_name() {
        let _g = heap_guard();
        // The stub only answers "data.txt" in read mode — anything else traps
        // (FileNotFoundError), same as the real host-capability contract.
        let _ = open_impl(str_val("missing.txt"), str_val("r"));
    }

    #[test]
    fn file_enter_retains_and_exit_closes() {
        let _g = heap_guard();
        let f = p2w_open(str_val("data.txt"), str_val("r"));
        let entered = unsafe { p2w_method0(f, "__enter__".as_ptr(), 9) };
        // Same object, now TWO owned references (f and entered).
        assert_eq!(entered, f);
        assert_eq!(rd(f as usize + 4), 2);
        let exited = p2w_file_exit(entered, V_NONE, V_NONE, V_NONE);
        assert_eq!(exited, V_NONE);
        p2w_release(f); // the original binding's own reference
    }

    #[test]
    fn list_equality_is_structural() {
        let _g = heap_guard();
        let a = p2w_list_new();
        p2w_list_append(a, p2w_int(1));
        p2w_list_append(a, p2w_int(2));
        let b = p2w_list_new();
        p2w_list_append(b, p2w_int(1));
        p2w_list_append(b, p2w_int(2));
        assert_eq!(p2w_eq(a, b), V_TRUE);
        p2w_list_append(b, p2w_int(3));
        assert_eq!(p2w_eq(a, b), V_FALSE);
    }

    #[test]
    fn releasing_a_list_releases_its_children() {
        let _g = heap_guard();
        let xs = p2w_list_new();
        let a = str_val("alpha"); // rc 1, transferred to the list on append
        p2w_list_append(xs, a);
        p2w_retain(a); // rc 2: the list + our test handle
        p2w_release(xs); // frees buffer/object and releases children: a 2 -> 1
        assert_eq!(shown(a), "alpha"); // still alive because we hold a ref
        p2w_release(a); // 1 -> 0: now freed (no leak)
    }

    #[test]
    fn setindex_releases_the_replaced_element() {
        let _g = heap_guard();
        let xs = p2w_list_new();
        let old = str_val("old");
        p2w_list_append(xs, old); // list owns `old`
        p2w_retain(old); // rc 2: list + handle
        p2w_setindex(xs, p2w_int(0), str_val("new")); // releases old (2 -> 1)
        assert_eq!(shown(old), "old"); // survives via our handle
        assert_eq!(shown(p2w_index(xs, p2w_int(0))), "new");
        p2w_release(old);
    }

    #[test]
    fn index_returns_an_owned_reference() {
        let _g = heap_guard();
        let xs = p2w_list_new();
        let s = str_val("hi");
        p2w_list_append(xs, s); // list owns s (rc 1)
        let got = p2w_index(xs, p2w_int(0)); // owned -> retains, rc 2
        assert_eq!(got, s);
        assert_eq!(rd(got as usize + 4), 2, "index hands back an owned ref");
    }

    // Note: division-by-zero / type errors call `trap`, which on the device
    // halts and in tests panics — but it panics *through* an `extern "C"` fn,
    // which aborts rather than unwinds, so it can't be asserted with
    // `#[should_panic]`. The detection logic itself is straightforward; the
    // happy-path arithmetic tests above cover the encode/decode round trip.
}

#[cfg(kani)]
mod proofs {
    //! Bounded proofs over the allocator — the layer every backend's memory
    //! story sits on, and the layer that produced the alloc-returns-0 bug.
    //! Run in CI (kani job) and locally via WSL: `cargo kani --manifest-path
    //! runtime/Cargo.toml`. Bounds are small (the solver pays per byte), but
    //! within them these hold for EVERY input, not a sample.
    use super::*;

    /// alloc's postcondition, for all sizes in bound: a nonzero, 4-aligned,
    /// in-bounds offset whose block never extends past the arena — or a
    /// loud trap (panic here). Returning 0 was the corruption bug's door.
    #[kani::proof]
    #[kani::unwind(4)]
    fn alloc_is_aligned_nonzero_in_bounds() {
        heap_reset();
        let n: usize = kani::any();
        kani::assume(n <= 32);
        let off = alloc(n);
        assert!(off != 0, "alloc must never return 0");
        assert!(off % 4 == 0, "payloads are 4-aligned");
        assert!(off + n <= HEAP_SIZE, "block stays inside the arena");
    }

    // --- floor division --------------------------------------------------
    //
    // No bounds below: every i32, every divisor. These cover the native
    // runtime's floor_div/floor_mod and the two shortcuts the compilers
    // emit instead of calling them. The shortcut proofs are over Rust
    // mirrors of the emitted code (the WAT and LLVM IR are generated text,
    // which Kani can't read); src/llvm.rs and src/codegen.rs point here.

    /// Python's // and % pair for x and y: x == q*y + r, with r zero or
    /// the divisor's sign and smaller than it. Exactly one pair fits, so
    /// meeting this IS being Python's floor division.
    fn is_floor_pair(x: i64, y: i64, q: i64, r: i64) -> bool {
        q * y + r == x && (r == 0 || (r < 0) == (y < 0)) && r.abs() < y.abs()
    }

    /// floor_div/floor_mod meet Python's definition. BOUNDED to 8-bit
    /// operands: the functions divide in 64 bits, and the solver pays for
    /// the whole 64-bit divider whatever the inputs (all i32 pairs ran 40
    /// minutes, 16-bit pairs 25, neither finished). The unit test
    /// floor_div_matches_python_on_every_12_bit_pair checks 12-bit pairs
    /// exhaustively; the native run oracle covers the rest by sample.
    #[kani::proof]
    #[kani::solver(cadical)]
    fn floor_div_and_mod_are_pythons() {
        let x = i64::from(kani::any::<i8>());
        let y = i64::from(kani::any::<i8>());
        kani::assume(y != 0);
        assert!(is_floor_pair(x, y, floor_div(x, y), floor_mod(x, y)));
    }

    /// `x // 2**k` is `x >> k` and `x % 2**k` is `x & (2**k - 1)`, for
    /// every i32 x and every k pow2_shift accepts (1..=30): the arithmetic
    /// shift already rounds toward minus infinity.
    #[kani::proof]
    #[kani::solver(cadical)]
    fn power_of_two_divisor_is_shift_and_mask() {
        let x: i32 = kani::any();
        let k: u32 = kani::any();
        kani::assume((1..=30).contains(&k));
        let d = 1i64 << k;
        assert!(i64::from(x >> k) == floor_div(i64::from(x), d));
        assert!(i64::from(x & ((1i32 << k) - 1)) == floor_mod(i64::from(x), d));
    }

    /// The native backend's inline // and % (int_floor_divmod in
    /// src/llvm.rs), for EVERY i32 pair. sdiv/srem give the truncated pair
    /// (q, r): a == q*d + r, r zero or the DIVIDEND's sign, |r| < |d|. Any
    /// remainder meeting the last two conditions is allowed here, which
    /// covers the real one. What is proved is the fix-up:
    ///  - the result m is zero or the DIVISOR's sign, and |m| < |d|;
    ///  - m moves by exactly one divisor (m == r + d) precisely when the
    ///    quotient drops by one, so fq*d + m == q*d + r == a by algebra;
    ///  - neither r + d nor q - 1 overflows i32 (Kani checks every
    ///    arithmetic step for overflow).
    /// Together that is Python's floor pair. Stated with additions only:
    /// a version that multiplied or divided did not finish in 40 minutes.
    /// For -2147483648 // -1 the IR traps before dividing; for % it
    /// divides by 1 instead, since srem is undefined there.
    #[kani::proof]
    #[kani::solver(cadical)]
    fn inline_sdiv_fixup_is_floor() {
        let a: i32 = kani::any();
        let b: i32 = kani::any();
        kani::assume(b != 0);
        let edge = a == i32::MIN && b == -1;
        let d = if edge { 1 } else { b }; // the % path's select
        let r: i32 = kani::any();
        kani::assume(r == 0 || (r < 0) == (a < 0));
        kani::assume(i64::from(r).abs() < i64::from(d).abs());
        // The quotient matters only through q - 1 not overflowing. A
        // truncated quotient is i32::MIN only for -2147483648 / 1, whose
        // remainder is 0; any other q is allowed.
        let q: i32 = kani::any();
        kani::assume(q != i32::MIN || r == 0);
        let fix = r != 0 && (r ^ d) < 0;
        let m = if fix { r + d } else { r };
        let fq = if fix { q - 1 } else { q };
        assert!(
            m == 0 || (m < 0) == (d < 0),
            "remainder takes the divisor's sign"
        );
        assert!(
            i64::from(m).abs() < i64::from(d).abs(),
            "and is smaller than it"
        );
        assert!(fix == (m != r) && (!fix || fq == q - 1) && (fix || fq == q));
        if edge {
            assert!(m == 0, "-2147483648 % -1 is 0");
        }
    }

    /// Two live allocations never overlap, for any sizes in bound.
    #[kani::proof]
    #[kani::unwind(4)]
    fn live_allocations_are_disjoint() {
        heap_reset();
        let a_n: usize = kani::any();
        let b_n: usize = kani::any();
        kani::assume(a_n <= 32 && b_n <= 32);
        let a = alloc(a_n);
        let b = alloc(b_n);
        assert!(a + a_n <= b || b + b_n <= a, "live blocks must be disjoint");
    }

    /// Freeing two neighbouring blocks merges them: for any sizes in bound,
    /// a request as large as both together reuses their space. (The heap
    /// invariants themselves are checked by the stress test: walking the
    /// heap with symbolic block sizes is too much for the solver.)
    #[kani::proof]
    #[kani::unwind(4)]
    fn freed_neighbours_merge() {
        heap_reset();
        let a_n: usize = kani::any();
        let b_n: usize = kani::any();
        kani::assume(a_n <= 32 && b_n <= 32);
        let a = alloc(a_n);
        let b = alloc(b_n);
        let guard = alloc(4);
        let both = block_size(a - 4) + block_size(b - 4) - 4;
        dealloc(a);
        dealloc(b);
        let c = alloc(both);
        assert!(c == a, "the merged block is reused");
        assert!(c + both <= guard - 4, "and ends below the guard");
    }

    /// Free-then-alloc of the same size reuses the freed block (first fit)
    /// and the reused offset still satisfies the postcondition.
    #[kani::proof]
    #[kani::unwind(6)]
    fn freelist_reuse_returns_the_freed_block() {
        heap_reset();
        let n: usize = kani::any();
        kani::assume(n > 0 && n <= 32);
        let a = alloc(n);
        let survivor = alloc(8);
        dealloc(a);
        let b = alloc(n);
        assert!(b == a, "first-fit must reuse the freed block");
        assert!(
            b + n <= survivor || survivor + 8 <= b,
            "reuse must not overlap the survivor"
        );
    }
}
