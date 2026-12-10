mod bot_observe;
mod game_host;
mod syscalls;
mod world_trace;

use std::borrow::Cow;
use std::cell::RefCell;
use std::collections::{BTreeSet, HashMap};
use std::ffi::c_int;

use glam::Vec3;

use super::ffi_types::CSharedEntity;
use super::pc_lexer::PcSourceTable;
use super::traits::GameEngineBridge;

pub use game_host::NativeGameHost;
pub(crate) use world_trace::{cluster_areas_visible_in_pvs, collect_box_cluster_areas};

/// True C variadic syscall function pointer signature supplied to `qagame`'s `dllEntry`.
///
/// Matches id Tech 3 / W:ET / ET:Legacy `intptr_t (QDECL *syscall)(intptr_t arg, ...)`.
pub type SyscallFn = unsafe extern "C" fn(isize, ...) -> isize;

type DllEntryFn = unsafe extern "C" fn(SyscallFn);
type VmMainFn = unsafe extern "C" fn(
    c_int,
    c_int,
    c_int,
    c_int,
    c_int,
    c_int,
    c_int,
    c_int,
    c_int,
    c_int,
    c_int,
    c_int,
    c_int,
) -> isize;

// SAFETY: `etgold_qagame_syscall` and `etgold_vm_call_guarded` are C ABI symbols compiled into
// this crate from `src/qagame_trampoline.c` by `build.rs` with these exact signatures.
unsafe extern "C" {
    /// True C variadic syscall trampoline compiled from `src/qagame_trampoline.c`.
    pub fn etgold_qagame_syscall(cmd: isize, ...) -> isize;

    /// Guarded `vmMain` invocation wrapper compiled from `src/qagame_trampoline.c` using a
    /// thread-local `sigsetjmp`/`setjmp` frame stack so `G_ERROR` unwinds cleanly without
    /// returning into `[[noreturn]]` C code.
    ///
    /// Returns `1` on normal completion (writing the return value to `*out_result`) or `0` if
    /// `G_ERROR` unwound via `longjmp` (or arguments / nesting depth were invalid).
    pub(super) fn etgold_vm_call_guarded(
        vm_main: VmMainFn,
        cmd: c_int,
        args: *const c_int,
        out_result: *mut isize,
    ) -> c_int;
}

/// Stored `G_LOCATE_GAME_DATA` shared entity table pointers for a loaded `qagame` module.
#[derive(Debug, Clone, Copy, Default)]
pub struct LocatedGameData {
    pub gentities: usize,
    pub num_gentities: usize,
    pub gentity_size: usize,
    pub clients: usize,
    pub client_size: usize,
}

/// W:ET / ET:Legacy `SVF_CAPSULE` (`entityShared_t::svFlags`, `src/qcommon/q_shared.h`).
const SVF_CAPSULE: i32 = 0x0000_0200;

#[derive(Debug, Clone)]
pub(super) struct CachedEntityPvs {
    absmin: [f32; 3],
    absmax: [f32; 3],
    cluster_areas: Vec<(i32, i32)>,
}

/// Per-[`NativeGameHost`] mutable syscall state scoped to a single host instance so multiple
/// hosts on the same thread never leak `LocatedGameData`, `PcSourceTable`, or cached entity areas.
#[derive(Debug, Default)]
pub(super) struct NativeHostContext {
    pub(super) located: LocatedGameData,
    pub(super) pc_sources: PcSourceTable,
    pub(super) entity_areas: HashMap<i32, (i32, i32)>,
    pub(super) entity_pvs: HashMap<i32, CachedEntityPvs>,
    pub(super) linked_entities: BTreeSet<i32>,
    pub(super) snapshot_callback_ext: bool,
    pub(super) entity_client_masks: HashMap<i32, u64>,
    pub(super) entities_in_box_scratch: Vec<i32>,
    pub(super) last_level_time_ms: i32,
}

impl NativeHostContext {
    pub(super) fn reset(&mut self) {
        self.located = LocatedGameData::default();
        self.pc_sources.clear();
        self.entity_areas.clear();
        self.entity_pvs.clear();
        self.linked_entities.clear();
        self.snapshot_callback_ext = false;
        self.entity_client_masks.clear();
        self.entities_in_box_scratch.clear();
        self.last_level_time_ms = 0;
    }

    const fn has_located_entities(&self) -> bool {
        self.located.gentities != 0
            && self.located.gentity_size >= std::mem::size_of::<CSharedEntity>()
            && self.located.num_gentities > 0
    }
}

#[derive(Clone, Copy)]
pub(super) struct ActiveCallContext {
    pub(super) engine: *mut (dyn GameEngineBridge + 'static),
    pub(super) host: *mut NativeHostContext,
    pub(super) vm_main: Option<VmMainFn>,
}

thread_local! {
    static ACTIVE_CALL_CONTEXT: RefCell<Option<ActiveCallContext>> =
        const { RefCell::new(None) };
}

fn active_call_context() -> Option<ActiveCallContext> {
    ACTIVE_CALL_CONTEXT.with(|cell| *cell.borrow())
}

pub(super) struct ActiveCallGuard {
    prev: Option<ActiveCallContext>,
}

impl ActiveCallGuard {
    /// Install `engine` and `host` as the scoped thread-local syscall context for the duration of
    /// a single `vmMain` call, restoring any previous context automatically on drop.
    #[cfg(test)]
    pub(super) fn install(engine: &mut dyn GameEngineBridge, host: &mut NativeHostContext) -> Self {
        Self::install_with_vm(engine, host, None)
    }

    /// Install `engine`, `host`, and optional `vm_main` (for re-entrant `BOTLIB_USER_COMMAND` /
    /// `BOTLIB_EA_COMMAND` callbacks into `GAME_CLIENT_THINK` / `GAME_CLIENT_COMMAND`) as the
    /// scoped thread-local syscall context, restoring any previous context automatically on drop.
    pub(super) fn install_with_vm(
        engine: &mut dyn GameEngineBridge,
        host: &mut NativeHostContext,
        vm_main: Option<VmMainFn>,
    ) -> Self {
        let raw_engine: *mut dyn GameEngineBridge = engine;
        // Erase lifetime strictly while this guard is live on the current thread stack; `Drop`
        // unconditionally restores the TLS slot before `engine` or `host` can be moved or dropped.
        // SAFETY: `transmute` only erases the trait-object lifetime while `ActiveCallGuard` keeps
        // `engine` borrowed on the stack and restores TLS in `Drop`.
        let static_engine: *mut (dyn GameEngineBridge + 'static) =
            unsafe { std::mem::transmute(raw_engine) };
        let ctx = ActiveCallContext {
            engine: static_engine,
            host: std::ptr::from_mut(host),
            vm_main,
        };
        let prev = ACTIVE_CALL_CONTEXT.with(|cell| cell.borrow_mut().replace(ctx));
        Self { prev }
    }
}

impl Drop for ActiveCallGuard {
    fn drop(&mut self) {
        let prev = self.prev.take();
        ACTIVE_CALL_CONTEXT.with(|cell| {
            *cell.borrow_mut() = prev;
        });
    }
}

/// Safely borrow raw C string bytes from a game-module pointer, scanning at most `max_len` bytes
/// before stopping (never performs an unbounded `strlen` / `CStr::from_ptr`).
///
/// # Safety
/// `ptr` must either be null or point to readable memory valid for lifetime `'a` up to the first
/// NUL byte or `max_len` bytes, whichever comes first.
pub(super) unsafe fn read_c_bytes<'a>(ptr: isize, max_len: usize) -> &'a [u8] {
    if ptr == 0 || max_len == 0 {
        return &[];
    }
    let base = ptr as *const u8;
    let mut len = 0usize;
    while len < max_len {
        // SAFETY: Caller guarantees `base` is readable up to the first NUL byte or `max_len`
        // bytes, whichever comes first.
        let byte = unsafe { *base.add(len) };
        if byte == 0 {
            break;
        }
        len += 1;
    }
    // SAFETY: All `len` bytes starting at `base` were verified readable and non-NUL above and
    // remain valid for `'a`.
    unsafe { std::slice::from_raw_parts(base, len) }
}

/// Safely read a bounded C NUL-terminated string from a game-module pointer, borrowing zero-copy
/// when the bytes are valid UTF-8 and decoding legacy Latin-1 / Windows-1252 bytes via
/// [`etgold_vfs::decode_et_wire_text`].
///
/// # Safety
/// `ptr` must either be null or point to readable memory valid for lifetime `'a` up to the first
/// NUL byte or `max_len` bytes, whichever comes first.
pub(super) unsafe fn read_c_str<'a>(ptr: isize, max_len: usize) -> Cow<'a, str> {
    // SAFETY: Caller upholds the bounded readable C string precondition of `read_c_bytes`.
    let bytes = unsafe { read_c_bytes(ptr, max_len) };
    etgold_vfs::decode_et_wire_text(bytes)
}

/// Safely copy a Rust string into a game-module output buffer of `buf_size` bytes with trailing NUL.
///
/// # Safety
/// `dst` must be null or point to a writable buffer of at least `buf_size` bytes.
unsafe fn write_c_str(dst: isize, buf_size: usize, text: &str) {
    if dst == 0 || buf_size == 0 {
        return;
    }
    let out = dst as *mut u8;
    let bytes = text.as_bytes();
    let copy_len = bytes.len().min(buf_size - 1);
    // SAFETY: Caller guarantees `dst` has at least `buf_size` writable bytes and `copy_len < buf_size`.
    unsafe {
        std::ptr::copy_nonoverlapping(bytes.as_ptr(), out, copy_len);
        *out.add(copy_len) = 0;
    }
}

/// Validate that `raw` is a non-null, properly aligned `*const T`.
#[inline]
fn aligned_const_ptr<T>(raw: isize) -> Option<*const T> {
    if raw == 0 {
        return None;
    }
    let ptr = raw as *const T;
    ptr.is_aligned().then_some(ptr)
}

/// Validate that `raw` is a non-null, properly aligned `*mut T`.
#[inline]
fn aligned_mut_ptr<T>(raw: isize) -> Option<*mut T> {
    if raw == 0 {
        return None;
    }
    let ptr = raw as *mut T;
    ptr.is_aligned().then_some(ptr)
}

/// Compute a validated, aligned pointer to element `idx` in a stride-indexed C array.
///
/// Returns `None` if `base == 0`, `stride < size_of::<T>()`, `idx * stride` or `base + offset`
/// overflows `usize`, or the resulting address is not aligned to `align_of::<T>()`.
#[inline]
pub(super) fn validated_strided_ptr<T>(base: usize, stride: usize, idx: usize) -> Option<*const T> {
    if base == 0 || stride < std::mem::size_of::<T>() {
        return None;
    }
    let offset = idx.checked_mul(stride)?;
    let addr = base.checked_add(offset)?;
    let ptr = addr as *const T;
    if ptr.is_null() || !ptr.is_aligned() {
        return None;
    }
    Some(ptr)
}

/// Compute a validated, aligned mutable pointer to element `idx` in a stride-indexed C array.
#[inline]
fn validated_strided_mut_ptr<T>(base: usize, stride: usize, idx: usize) -> Option<*mut T> {
    validated_strided_ptr::<T>(base, stride, idx).map(<*const T>::cast_mut)
}

/// Decode an id Tech 3 VM float-as-int syscall argument (`_vmf`).
#[inline]
fn vmf(raw: isize) -> f32 {
    f32::from_bits(raw as u32)
}

/// Encode an `f32` return value using id Tech 3's `FloatAsInt` convention.
#[inline]
fn float_as_int(value: f32) -> isize {
    (value.to_bits() as i32) as isize
}

/// Safely read an optional `const vec3_t` (`*const [f32; 3]`), returning `Vec3::ZERO` if null or
/// misaligned.
///
/// # Safety
/// `ptr` must be null or point to three aligned readable `f32` values.
unsafe fn read_opt_vec3(ptr: isize) -> Vec3 {
    let Some(p) = aligned_const_ptr::<[f32; 3]>(ptr) else {
        return Vec3::ZERO;
    };
    // SAFETY: `p` is non-null, aligned for `[f32; 3]`, and caller guarantees 3 readable `f32`s.
    let arr = unsafe { *p };
    Vec3::from_array(arr)
}

#[inline]
fn arg(args: &[isize], idx: usize) -> isize {
    args.get(idx).copied().unwrap_or(0)
}
