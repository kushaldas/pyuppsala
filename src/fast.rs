//! Low-level x86_64/PyO3 fast-path primitives for pyuppsala:
//! - Zero-copy immutable Python buffer backing (`InputBacking`, `RawBytesInput`)
//! - Runtime-dispatched AVX2 UTF-8 validation (runs with the GIL released)
//! - GIL-aware low-overhead `DocLock<T>` (single-load fast path under the GIL,
//!   full atomic reader/writer lock when detached threads are active)
//! - Fast zero-alloc ElementPath pattern parser for common `find`/`findall` queries

use pyo3::exceptions::{PyRuntimeError, PyValueError};
use pyo3::prelude::*;
use pyo3::types::{PyBytes, PyString};
use std::cell::{RefCell, UnsafeCell};
use std::marker::PhantomData;
use std::ops::{Deref, DerefMut};
use std::sync::atomic::{AtomicI32, AtomicU32, Ordering};
use std::sync::{Arc, Condvar, Mutex};

// ---------------------------------------------------------------------------
// Zero-copy InputBacking
// ---------------------------------------------------------------------------

/// Backing storage for an `OwnedDoc`. Keeps either a Rust-owned `String` or an
/// immutable Python `bytes` / `str` object alive so `uppsala::Document<'a>` can
/// borrow slices directly from the Python buffer without copying megabytes.
pub(crate) enum InputBacking {
    Owned(String),
    PyBytes {
        _obj: Py<PyBytes>,
        ptr: *const u8,
        len: usize,
    },
    PyStr {
        _obj: Py<PyString>,
        ptr: *const u8,
        len: usize,
    },
}

// SAFETY: `Py<PyBytes>` and `Py<PyString>` are `Send + Sync` (PyO3 defers
// decref until the GIL is held if dropped off-GIL). Both Python `bytes` and
// `str` are strictly immutable for their lifetime, so `(ptr, len)` remains
// valid and immutable as long as `_obj` is held.
unsafe impl Send for InputBacking {}
unsafe impl Sync for InputBacking {}

impl InputBacking {
    #[inline(always)]
    pub(crate) fn as_str(&self) -> &str {
        match self {
            InputBacking::Owned(s) => s.as_str(),
            InputBacking::PyBytes { ptr, len, .. } | InputBacking::PyStr { ptr, len, .. } => {
                // SAFETY: UTF-8 validity was established when constructing this variant,
                // and `_obj` keeps the immutable Python buffer alive for `&self`.
                unsafe { std::str::from_utf8_unchecked(std::slice::from_raw_parts(*ptr, *len)) }
            }
        }
    }

    /// Return a zero-copy Python `bytes` or `str` handle when backed by an
    /// immutable Python object, or fresh `PyBytes` for an owned Rust `String`.
    pub(crate) fn raw_py_object(&self, py: Python<'_>) -> Option<Py<PyAny>> {
        match self {
            InputBacking::PyBytes { _obj, ptr, len } => {
                let bound = _obj.bind(py);
                let raw = bound.as_bytes();
                if raw.as_ptr() == *ptr && raw.len() == *len {
                    Some(_obj.clone_ref(py).into_any())
                } else {
                    // SAFETY: `(ptr, len)` is a verified sub-slice (BOM-stripped)
                    // of `_obj`'s immutable byte buffer, which stays alive for `&self`.
                    let slice = unsafe { std::slice::from_raw_parts(*ptr, *len) };
                    Some(PyBytes::new(py, slice).into_any().unbind())
                }
            }
            InputBacking::PyStr { _obj, .. } => Some(_obj.clone_ref(py).into_any()),
            InputBacking::Owned(s) => {
                (!s.is_empty()).then(|| PyBytes::new(py, s.as_bytes()).into_any().unbind())
            }
        }
    }
}

/// Extracted Python bytes input ready for GIL-free UTF-8 validation and parsing.
pub(crate) enum RawBytesInput {
    ZeroCopyUtf8 {
        obj: Py<PyBytes>,
        ptr: *const u8,
        len: usize,
    },
    OwnedUtf8(Vec<u8>),
    Decoded(String),
}

// SAFETY: `Py<PyBytes>` is Send and its buffer is immutable while `obj` is alive.
unsafe impl Send for RawBytesInput {}

impl RawBytesInput {
    /// Inspect BOM / UTF-16 on a Python `bytes` object without copying UTF-8 data.
    pub(crate) fn from_py_bytes(bytes: &Bound<'_, PyBytes>) -> Result<Self, String> {
        let data = bytes.as_bytes();
        if data.len() >= 2 {
            if data[0] == 0xFF && data[1] == 0xFE {
                return Ok(RawBytesInput::Decoded(decode_utf16_raw(&data[2..], false)?));
            }
            if data[0] == 0xFE && data[1] == 0xFF {
                return Ok(RawBytesInput::Decoded(decode_utf16_raw(&data[2..], true)?));
            }
            if data.len() >= 3 && data[0] == 0xEF && data[1] == 0xBB && data[2] == 0xBF {
                return Ok(RawBytesInput::ZeroCopyUtf8 {
                    obj: bytes.clone().unbind(),
                    // SAFETY: `data.len() >= 3` guarantees `ptr + 3` is in bounds
                    // of the immutable `PyBytes` buffer kept alive by `obj`.
                    ptr: unsafe { data.as_ptr().add(3) },
                    len: data.len() - 3,
                });
            }
            if data[0] == 0x00 && data[1] == 0x3C {
                return Ok(RawBytesInput::Decoded(decode_utf16_raw(data, true)?));
            }
            if data[0] == 0x3C && data[1] == 0x00 {
                return Ok(RawBytesInput::Decoded(decode_utf16_raw(data, false)?));
            }
        }
        Ok(RawBytesInput::ZeroCopyUtf8 {
            obj: bytes.clone().unbind(),
            ptr: data.as_ptr(),
            len: data.len(),
        })
    }

    /// Fallback for non-`bytes` byte-like objects (e.g., `bytearray`, `memoryview`).
    pub(crate) fn from_slice_copy(data: &[u8]) -> Result<Self, String> {
        if data.len() >= 2 {
            if data[0] == 0xFF && data[1] == 0xFE {
                return Ok(RawBytesInput::Decoded(decode_utf16_raw(&data[2..], false)?));
            }
            if data[0] == 0xFE && data[1] == 0xFF {
                return Ok(RawBytesInput::Decoded(decode_utf16_raw(&data[2..], true)?));
            }
            if data.len() >= 3 && data[0] == 0xEF && data[1] == 0xBB && data[2] == 0xBF {
                return Ok(RawBytesInput::OwnedUtf8(data[3..].to_vec()));
            }
            if data[0] == 0x00 && data[1] == 0x3C {
                return Ok(RawBytesInput::Decoded(decode_utf16_raw(data, true)?));
            }
            if data[0] == 0x3C && data[1] == 0x00 {
                return Ok(RawBytesInput::Decoded(decode_utf16_raw(data, false)?));
            }
        }
        Ok(RawBytesInput::OwnedUtf8(data.to_vec()))
    }

    /// Validate UTF-8 (safe to run with the GIL released!) and produce an `InputBacking`.
    pub(crate) fn into_backing(self) -> Result<InputBacking, String> {
        match self {
            RawBytesInput::ZeroCopyUtf8 { obj, ptr, len } => {
                // SAFETY: `obj` keeps the immutable `PyBytes` buffer alive and
                // `(ptr, len)` was derived from `obj.as_bytes()` in `from_py_bytes`.
                let slice = unsafe { std::slice::from_raw_parts(ptr, len) };
                validate_utf8_fast(slice).map_err(|e| format!("1:1: Invalid UTF-8: {}", e))?;
                Ok(InputBacking::PyBytes {
                    _obj: obj,
                    ptr,
                    len,
                })
            }
            RawBytesInput::OwnedUtf8(vec) => {
                validate_utf8_fast(&vec).map_err(|e| format!("1:1: Invalid UTF-8: {}", e))?;
                // SAFETY: `validate_utf8_fast` verified UTF-8.
                let s = unsafe { String::from_utf8_unchecked(vec) };
                Ok(InputBacking::Owned(s))
            }
            RawBytesInput::Decoded(s) => Ok(InputBacking::Owned(s)),
        }
    }
}

/// Borrow a Python `str`'s cached UTF-8 buffer directly via CPython's Stable ABI
/// (`PyUnicode_AsUTF8AndSize`, abi3 >= 3.10). Zero copy, zero UTF-8 re-validation.
#[inline]
pub(crate) fn extract_str_backing(
    py: Python<'_>,
    s: &Bound<'_, PyString>,
) -> PyResult<InputBacking> {
    let mut size: pyo3::ffi::Py_ssize_t = 0;
    // SAFETY: `s` is a valid Python `str` bound to the current GIL token `py`.
    let ptr = unsafe { pyo3::ffi::PyUnicode_AsUTF8AndSize(s.as_ptr(), &mut size) };
    if ptr.is_null() {
        return Err(PyErr::fetch(py));
    }
    Ok(InputBacking::PyStr {
        _obj: s.clone().unbind(),
        ptr: ptr as *const u8,
        len: size as usize,
    })
}

/// Borrow `&str` from a Python `str` without allocating.
///
/// The returned `&'a str` is tied to the borrow `&'a Bound<'_, PyString>` so
/// the reference cannot outlive the `Bound` handle that keeps the Python
/// string object alive.
#[inline(always)]
pub(crate) fn pystr_as_str<'a>(py: Python<'_>, s: &'a Bound<'_, PyString>) -> PyResult<&'a str> {
    let mut size: pyo3::ffi::Py_ssize_t = 0;
    // SAFETY: `s` is a valid Python `str` bound to the current GIL token `py`.
    let ptr = unsafe { pyo3::ffi::PyUnicode_AsUTF8AndSize(s.as_ptr(), &mut size) };
    if ptr.is_null() {
        return Err(PyErr::fetch(py));
    }
    // SAFETY: CPython guarantees valid UTF-8 for the lifetime of `s`, and the
    // returned `&'a str` cannot outlive `&'a Bound<'_, PyString>`.
    Ok(unsafe {
        std::str::from_utf8_unchecked(std::slice::from_raw_parts(ptr as *const u8, size as usize))
    })
}

/// Decode a UTF-16 byte slice (with BOM already stripped) into a Rust `String`.
pub(crate) fn decode_utf16_raw(bytes: &[u8], big_endian: bool) -> Result<String, String> {
    let endian = if big_endian { "BE" } else { "LE" };
    if bytes.len() % 2 != 0 {
        return Err(format!(
            "1:1: Invalid UTF-16 {}: odd number of bytes",
            endian
        ));
    }
    let code_units: Vec<u16> = bytes
        .chunks_exact(2)
        .map(|chunk| {
            if big_endian {
                u16::from_be_bytes([chunk[0], chunk[1]])
            } else {
                u16::from_le_bytes([chunk[0], chunk[1]])
            }
        })
        .collect();
    String::from_utf16(&code_units).map_err(|e| format!("1:1: Invalid UTF-16 {}: {}", endian, e))
}

// ---------------------------------------------------------------------------
// AVX2-accelerated UTF-8 validator (resumes 32-byte ASCII loop after UTF-8 chars)
// ---------------------------------------------------------------------------

/// Validate that `bytes` is well-formed UTF-8, using a runtime-dispatched
/// AVX2 ASCII-fast loop on x86_64 and falling back to `std::str::from_utf8`.
///
/// On failure, revalidates the full slice with `std::str::from_utf8` so the
/// returned `Utf8Error::valid_up_to()` offset is always relative to the start
/// of `bytes` regardless of CPU features.
#[inline]
pub(crate) fn validate_utf8_fast(bytes: &[u8]) -> Result<(), std::str::Utf8Error> {
    #[cfg(target_arch = "x86_64")]
    {
        if bytes.len() >= 32 && std::arch::is_x86_feature_detected!("avx2") {
            // SAFETY: AVX2 availability verified above.
            if unsafe { validate_utf8_avx2(bytes) }.is_ok() {
                return Ok(());
            }
            return std::str::from_utf8(bytes).map(|_| ());
        }
    }
    std::str::from_utf8(bytes).map(|_| ())
}

/// AVX2-accelerated UTF-8 validator that scans 64-byte pure-ASCII runs in
/// hardware and delegates short non-ASCII runs to `std::str::from_utf8`.
///
/// # Safety
/// Caller must verify that the CPU supports `avx2` before invoking this function.
#[cfg(target_arch = "x86_64")]
#[target_feature(enable = "avx2")]
unsafe fn validate_utf8_avx2(bytes: &[u8]) -> Result<(), std::str::Utf8Error> {
    use std::arch::x86_64::*;

    let mut pos = 0usize;
    let len = bytes.len();
    while pos + 32 <= len {
        // Unroll 2x (64 bytes/iter) for pure ASCII runs (99.9% of XML/SAML).
        if pos + 64 <= len {
            let c0 = _mm256_loadu_si256(bytes.as_ptr().add(pos) as *const __m256i);
            let c1 = _mm256_loadu_si256(bytes.as_ptr().add(pos + 32) as *const __m256i);
            let combined = _mm256_or_si256(c0, c1);
            if _mm256_movemask_epi8(combined) == 0 {
                pos += 64;
                continue;
            }
        }
        let chunk = _mm256_loadu_si256(bytes.as_ptr().add(pos) as *const __m256i);
        let mask = _mm256_movemask_epi8(chunk) as u32;
        if mask == 0 {
            pos += 32;
            continue;
        }
        pos += mask.trailing_zeros() as usize;
        // Validate the contiguous non-ASCII run (typically 2-6 bytes for a
        // European accented name) and then resume the 64-byte AVX2 loop!
        let run_start = pos;
        while pos < len && bytes[pos] >= 0x80 {
            pos += 1;
        }
        std::str::from_utf8(&bytes[run_start..pos])?;
    }
    if pos < len {
        std::str::from_utf8(&bytes[pos..])?;
    }
    Ok(())
}

// ---------------------------------------------------------------------------
// GIL-aware zero-atomic-fast-path RwLock (`DocLock<T>`)
// ---------------------------------------------------------------------------

const WRITE_LOCKED: i32 = -1;
const WRITER_WAITING: i32 = 1 << 30;
const READER_MASK: i32 = WRITER_WAITING - 1;

const REENTRANT_WRITE_ERR: &str =
    "Cannot mutate Document while an active borrow or detached operation holds a lock on it";
const REENTRANT_BORROW_ERR: &str =
    "Cannot access Document while an active conflicting borrow is held on it";
const NESTED_LOCK_ORDER_ERR: &str =
    "Cannot acquire contended Document lock out of canonical lock order while holding another Document lock";

thread_local! {
    /// Atomically-acquired `DocLock` guards currently held by this thread as
    /// `(lock_addr, is_write)`. Never touched on the uncontended GIL fast path
    /// (`detached_active == 0`), so hot `.tag`/`__len__`/`.get` calls pay zero
    /// thread-local overhead.
    static HELD_ATOMIC_LOCKS: RefCell<Vec<(usize, bool)>> = const { RefCell::new(Vec::new()) };
}

#[inline]
fn record_lock_held(addr: usize, is_write: bool) {
    HELD_ATOMIC_LOCKS.with(|cell| cell.borrow_mut().push((addr, is_write)));
}

#[inline]
fn release_lock_held(addr: usize, is_write: bool) {
    HELD_ATOMIC_LOCKS.with(|cell| {
        let mut v = cell.borrow_mut();
        if let Some(pos) = v.iter().rposition(|&(a, w)| a == addr && w == is_write) {
            v.swap_remove(pos);
        }
    });
}

#[inline]
fn current_thread_holds_lock(addr: usize) -> Option<bool> {
    HELD_ATOMIC_LOCKS.with(|cell| {
        let v = cell.borrow();
        let mut saw_read = false;
        for &(a, is_write) in v.iter() {
            if a == addr {
                if is_write {
                    return Some(true);
                }
                saw_read = true;
            }
        }
        saw_read.then_some(false)
    })
}

/// Returns `true` if this thread may safely block waiting for `target_addr`
/// without violating the global ascending-address lock order across all locks
/// it currently holds.
#[inline]
fn can_block_for_lock(target_addr: usize) -> bool {
    HELD_ATOMIC_LOCKS.with(|cell| {
        let v = cell.borrow();
        v.iter().all(|&(held_addr, _)| held_addr < target_addr)
    })
}

/// Reader/writer lock optimized for Python extensions:
/// - When no detached (off-GIL) thread is accessing this document
///   (`detached_active == 0`), a GIL-holding thread acquires a read or write
///   guard with a single `Acquire` load and a non-atomic GIL-serialized borrow
///   counter (`gil_borrows`) on the same cache line (~0.5 ns, zero atomic
///   RMWs, zero libc `pthread_mutex_lock`). Conflicting re-entrant borrows
///   (such as a GC callback or finalizer calling `el.clear()` during
///   `el.items()`) and re-entrant `enter_detached` calls while a fast-path
///   borrow is active fail fast with `RuntimeError`.
/// - Whenever any thread enters `py.detach` for this document, it verifies
///   `gil_borrows == 0` and increments `detached_active` *before* releasing
///   the GIL, and decrements it *after* dropping its detached lock guard.
///   While `detached_active > 0`, both GIL and detached threads use the atomic
///   reader/writer lock with `Condvar` blocking on contention.
/// - Contended GIL-side acquisitions release the GIL via `py.detach` before
///   sleeping on the `Condvar`, preventing GIL/lock inversion deadlocks with
///   detached operations that re-acquire the GIL for callbacks (such as
///   `Document._stream_c14n`). Same-thread re-entrant write attempts from
///   callbacks fail fast with `RuntimeError` instead of self-deadlocking.
pub(crate) struct DocLock<T> {
    detached_active: AtomicU32,
    /// Active GIL fast-path borrows: `0` = none, `> 0` = reader count, `-1` = writer.
    ///
    /// Invariant: accessed ONLY while holding the Python GIL (`Python<'_>`),
    /// and strictly mutually exclusive with `detached_active > 0` (checked
    /// under the GIL before incrementing `detached_active` in `enter_detached`).
    gil_borrows: UnsafeCell<i32>,
    state: AtomicI32,
    wait_mu: Mutex<()>,
    wait_cv: Condvar,
    data: UnsafeCell<T>,
}

// SAFETY: `DocLock<T>` synchronizes all concurrent access across threads.
unsafe impl<T: Send> Send for DocLock<T> {}
unsafe impl<T: Send + Sync> Sync for DocLock<T> {}

/// Shared read guard returned by [`DocLock::read_gil`], [`DocLock::lock_read_write_gil`],
/// [`DocLock::lock_two_read_gil`], or [`DetachedDoc::try_read`].
pub(crate) struct DocReadGuard<'a, T> {
    lock: *const DocLock<T>,
    /// Keeps `detached_active > 0` and the `Arc` alive until after `Drop::drop`
    /// releases the atomic lock state (set on all GIL-side atomic guards).
    _detached: Option<DetachedDoc<T>>,
    atomic: bool,
    _marker: PhantomData<&'a DocLock<T>>,
}

impl<'a, T> DocReadGuard<'a, T> {
    #[inline(always)]
    fn fast(lock: &'a DocLock<T>) -> Self {
        DocReadGuard {
            lock,
            _detached: None,
            atomic: false,
            _marker: PhantomData,
        }
    }

    #[inline(always)]
    fn lock_ref(&self) -> &DocLock<T> {
        // SAFETY: `lock` is valid for `'a` when `_detached` is `None`, or kept
        // alive by `_detached` until after `Drop::drop` finishes.
        unsafe { &*self.lock }
    }
}

impl<T> Deref for DocReadGuard<'_, T> {
    type Target = T;
    #[inline(always)]
    fn deref(&self) -> &T {
        // SAFETY: shared access is guaranteed by either the GIL fast-path
        // (`detached_active == 0` while GIL held) or the atomic reader count.
        unsafe { &*self.lock_ref().data.get() }
    }
}

impl<T> Drop for DocReadGuard<'_, T> {
    #[inline(always)]
    fn drop(&mut self) {
        let lock = self.lock_ref();
        if self.atomic {
            release_lock_held(lock.addr(), false);
            lock.unlock_read_atomic();
        } else {
            // SAFETY: Fast-path guards are only created while holding the GIL
            // when `detached_active == 0`, are `!Send`/`!Sync`, and cannot be
            // dropped off-GIL. `enter_detached` rejects new detached tokens
            // while `gil_borrows != 0`, keeping all accesses GIL-serialized.
            unsafe {
                let b = lock.gil_borrows.get();
                debug_assert!(*b > 0);
                *b -= 1;
            }
        }
    }
}

/// Exclusive write guard returned by [`DocLock::write_gil`], [`DocLock::lock_read_write_gil`],
/// or [`DetachedDoc::try_write`].
pub(crate) struct DocWriteGuard<'a, T> {
    lock: *const DocLock<T>,
    /// Keeps `detached_active > 0` and the `Arc` alive until after `Drop::drop`
    /// releases the atomic lock state (set on all GIL-side atomic guards).
    _detached: Option<DetachedDoc<T>>,
    atomic: bool,
    _marker: PhantomData<&'a DocLock<T>>,
}

impl<'a, T> DocWriteGuard<'a, T> {
    #[inline(always)]
    fn fast(lock: &'a DocLock<T>) -> Self {
        DocWriteGuard {
            lock,
            _detached: None,
            atomic: false,
            _marker: PhantomData,
        }
    }

    #[inline(always)]
    fn lock_ref(&self) -> &DocLock<T> {
        // SAFETY: `lock` is valid for `'a` when `_detached` is `None`, or kept
        // alive by `_detached` until after `Drop::drop` finishes.
        unsafe { &*self.lock }
    }
}

impl<T> Deref for DocWriteGuard<'_, T> {
    type Target = T;
    #[inline(always)]
    fn deref(&self) -> &T {
        // SAFETY: exclusive access is guaranteed by either the GIL fast-path
        // (`detached_active == 0` while GIL held) or `state == WRITE_LOCKED`.
        unsafe { &*self.lock_ref().data.get() }
    }
}

impl<T> DerefMut for DocWriteGuard<'_, T> {
    #[inline(always)]
    fn deref_mut(&mut self) -> &mut T {
        // SAFETY: exclusive access is guaranteed by either the GIL fast-path
        // (`detached_active == 0` while GIL held) or `state == WRITE_LOCKED`.
        unsafe { &mut *self.lock_ref().data.get() }
    }
}

impl<T> Drop for DocWriteGuard<'_, T> {
    #[inline(always)]
    fn drop(&mut self) {
        let lock = self.lock_ref();
        if self.atomic {
            release_lock_held(lock.addr(), true);
            lock.unlock_write_atomic();
        } else {
            // SAFETY: Same GIL-serialized invariant as `DocReadGuard::drop`.
            unsafe {
                let b = lock.gil_borrows.get();
                debug_assert_eq!(*b, -1);
                *b = 0;
            }
        }
    }
}

/// Token held across `py.detach(...)` by an off-GIL closure accessing a `DocLock`.
/// Ensures `detached_active` stays > 0 for the entire detached operation and
/// decrements with `Release` ordering when dropped.
pub(crate) struct DetachedDoc<T> {
    arc: Arc<DocLock<T>>,
}

impl<T> DetachedDoc<T> {
    /// Acquire a shared read guard from an off-GIL thread via the atomic RwLock
    /// path, failing fast if blocking would violate the global lock order
    /// relative to locks already held by this thread.
    #[inline]
    pub(crate) fn try_read(&self) -> Result<DocReadGuard<'_, T>, &'static str> {
        let addr = self.arc.addr();
        if current_thread_holds_lock(addr) == Some(true) {
            return Err(REENTRANT_WRITE_ERR);
        }
        if !self.arc.try_lock_read_atomic_raw() {
            if !can_block_for_lock(addr) {
                return Err(NESTED_LOCK_ORDER_ERR);
            }
            self.arc.lock_read_slow_raw();
        }
        record_lock_held(addr, false);
        Ok(DocReadGuard {
            lock: Arc::as_ptr(&self.arc),
            _detached: None,
            atomic: true,
            _marker: PhantomData,
        })
    }

    /// Acquire an exclusive write guard from an off-GIL thread via the atomic
    /// RwLock path, failing fast if the current thread already holds a lock on
    /// this document (e.g., from a `_stream_c14n` callback) or if blocking
    /// would violate the global lock order.
    #[inline]
    pub(crate) fn try_write(&self) -> Result<DocWriteGuard<'_, T>, &'static str> {
        let addr = self.arc.addr();
        if current_thread_holds_lock(addr).is_some() {
            return Err(REENTRANT_WRITE_ERR);
        }
        if !self.arc.try_lock_write_atomic_raw() {
            if !can_block_for_lock(addr) {
                return Err(NESTED_LOCK_ORDER_ERR);
            }
            self.arc.lock_write_slow_raw();
        }
        record_lock_held(addr, true);
        Ok(DocWriteGuard {
            lock: Arc::as_ptr(&self.arc),
            _detached: None,
            atomic: true,
            _marker: PhantomData,
        })
    }
}

impl<T> Drop for DetachedDoc<T> {
    #[inline]
    fn drop(&mut self) {
        self.arc.detached_active.fetch_sub(1, Ordering::Release);
    }
}

impl<T> DocLock<T> {
    /// Observe contention without acquiring the document lock.
    pub(crate) fn contention_state(&self) -> (bool, u32) {
        let state = self.state.load(Ordering::Acquire);
        let writer_waiting = state >= 0 && state & WRITER_WAITING != 0;
        (writer_waiting, self.detached_active.load(Ordering::Acquire))
    }

    /// Wrap `val` in an unlocked `DocLock`.
    #[inline]
    pub(crate) fn new(val: T) -> Self {
        DocLock {
            detached_active: AtomicU32::new(0),
            gil_borrows: UnsafeCell::new(0),
            state: AtomicI32::new(0),
            wait_mu: Mutex::new(()),
            wait_cv: Condvar::new(),
            data: UnsafeCell::new(val),
        }
    }

    #[inline(always)]
    fn addr(&self) -> usize {
        self as *const Self as usize
    }

    /// Try to acquire a GIL-serialized fast-path read guard.
    ///
    /// # Safety
    /// Caller must hold the Python GIL and have observed `detached_active == 0`.
    #[inline(always)]
    unsafe fn try_read_gil_fast_raw(&self) -> Result<DocReadGuard<'_, T>, &'static str> {
        let b = self.gil_borrows.get();
        let cur = *b;
        if cur < 0 || cur == i32::MAX {
            return Err(REENTRANT_BORROW_ERR);
        }
        *b = cur + 1;
        Ok(DocReadGuard::fast(self))
    }

    /// Try to acquire a GIL-serialized fast-path write guard.
    ///
    /// # Safety
    /// Caller must hold the Python GIL and have observed `detached_active == 0`.
    #[inline(always)]
    unsafe fn try_write_gil_fast_raw(&self) -> Result<DocWriteGuard<'_, T>, &'static str> {
        let b = self.gil_borrows.get();
        if *b != 0 {
            return Err(REENTRANT_WRITE_ERR);
        }
        *b = -1;
        Ok(DocWriteGuard::fast(self))
    }

    /// Try to acquire fast-path `(read, write)` guards on two distinct documents.
    ///
    /// # Safety
    /// Caller must hold the Python GIL and have observed `detached_active == 0`
    /// on both `src` and `dst`.
    #[inline(always)]
    unsafe fn try_lock_read_write_gil_fast_raw<'a>(
        src: &'a Arc<Self>,
        dst: &'a Arc<Self>,
    ) -> Result<(DocReadGuard<'a, T>, DocWriteGuard<'a, T>), &'static str> {
        if Arc::ptr_eq(src, dst) {
            return Err(REENTRANT_WRITE_ERR);
        }
        let sb = src.gil_borrows.get();
        let db = dst.gil_borrows.get();
        let s_cur = *sb;
        if s_cur < 0 || s_cur == i32::MAX || *db != 0 {
            return Err(REENTRANT_WRITE_ERR);
        }
        *sb = s_cur + 1;
        *db = -1;
        Ok((DocReadGuard::fast(src), DocWriteGuard::fast(dst)))
    }

    /// Try to acquire fast-path `(read, read)` guards on two documents.
    ///
    /// # Safety
    /// Caller must hold the Python GIL and have observed `detached_active == 0`
    /// on both `a` and `b`.
    #[inline(always)]
    unsafe fn try_lock_two_read_gil_fast_raw<'a>(
        a: &'a Arc<Self>,
        b: &'a Arc<Self>,
    ) -> Result<(DocReadGuard<'a, T>, DocReadGuard<'a, T>), &'static str> {
        if Arc::ptr_eq(a, b) {
            let ab = a.gil_borrows.get();
            let cur = *ab;
            if cur < 0 || cur > i32::MAX - 2 {
                return Err(REENTRANT_BORROW_ERR);
            }
            *ab = cur + 2;
        } else {
            let ab = a.gil_borrows.get();
            let bb = b.gil_borrows.get();
            let a_cur = *ab;
            let b_cur = *bb;
            if a_cur < 0 || a_cur == i32::MAX || b_cur < 0 || b_cur == i32::MAX {
                return Err(REENTRANT_BORROW_ERR);
            }
            *ab = a_cur + 1;
            *bb = b_cur + 1;
        }
        Ok((DocReadGuard::fast(a), DocReadGuard::fast(b)))
    }

    /// Check that no GIL fast-path borrow is active and increment
    /// `detached_active` to produce a `DetachedDoc`.
    ///
    /// # Safety
    /// Caller must hold the Python GIL.
    #[inline]
    unsafe fn try_enter_detached_raw(arc: &Arc<Self>) -> Result<DetachedDoc<T>, &'static str> {
        if *arc.gil_borrows.get() != 0 {
            return Err(REENTRANT_BORROW_ERR);
        }
        arc.detached_active.fetch_add(1, Ordering::AcqRel);
        Ok(DetachedDoc {
            arc: Arc::clone(arc),
        })
    }

    /// Acquire a read guard while holding the Python GIL.
    ///
    /// Rejects re-entrant reads while a GIL fast-path write borrow is active.
    /// Releases the GIL if contended with an active detached operation so
    /// callbacks that re-acquire the GIL cannot deadlock. Re-entrant reads on
    /// the same thread bypass `WRITER_WAITING`. Nested contended reads that
    /// would violate the ascending address lock order fail fast with
    /// `RuntimeError`. Keeps `detached_active > 0` until the atomic guard
    /// drops so no concurrent GIL thread can take the fast path.
    #[inline(always)]
    pub(crate) fn read_gil<'a>(
        self: &'a Arc<Self>,
        py: Python<'a>,
    ) -> PyResult<DocReadGuard<'a, T>>
    where
        T: Send + Sync,
    {
        if self.detached_active.load(Ordering::Acquire) == 0 {
            // SAFETY: `py` proves the GIL is held and `detached_active == 0`.
            return unsafe { self.try_read_gil_fast_raw() }.map_err(PyRuntimeError::new_err);
        }
        let detached = DocLock::enter_detached(self, py)?;
        DocLock::read_gil_with_detached(detached, py)
    }

    /// Acquire a write guard while holding the Python GIL.
    ///
    /// Returns `RuntimeError` if any GIL fast-path borrow is active on this
    /// document (for example, a GC finalizer or callback mutating a document
    /// being read by `ElementBase::items()`), if the current thread already
    /// holds an atomic lock on this document (e.g., from a `_stream_c14n`
    /// callback), or if blocking would violate the global lock order relative
    /// to locks already held by this thread. When another thread holds the
    /// lock, releases the GIL while waiting so detached threads needing the
    /// GIL can finish without deadlocking. Keeps `detached_active > 0` until
    /// the atomic guard drops so no concurrent GIL thread can take the fast
    /// path.
    #[inline(always)]
    pub(crate) fn write_gil<'a>(
        self: &'a Arc<Self>,
        py: Python<'a>,
    ) -> PyResult<DocWriteGuard<'a, T>>
    where
        T: Send + Sync,
    {
        if self.detached_active.load(Ordering::Acquire) == 0 {
            // SAFETY: `py` proves the GIL is held and `detached_active == 0`.
            return unsafe { self.try_write_gil_fast_raw() }.map_err(PyRuntimeError::new_err);
        }
        let detached = DocLock::enter_detached(self, py)?;
        DocLock::write_gil_with_detached(detached, py)
    }

    /// Lock two distinct documents (`src` for reading, `dst` for writing) in
    /// canonical `Arc` address order while holding the GIL.
    ///
    /// Takes the GIL-tracked fast path only when *both* documents have
    /// `detached_active == 0` (neither can release the GIL). Otherwise marks
    /// both documents detached up front and acquires tracked atomic guards so
    /// an earlier guard is never left untracked if the second lock releases the
    /// GIL while waiting. Nested contended acquisitions that violate the global
    /// ascending lock order fail fast with `RuntimeError`.
    #[inline]
    pub(crate) fn lock_read_write_gil<'a>(
        py: Python<'a>,
        src: &'a Arc<Self>,
        dst: &'a Arc<Self>,
    ) -> PyResult<(DocReadGuard<'a, T>, DocWriteGuard<'a, T>)>
    where
        T: Send + Sync,
    {
        if Arc::ptr_eq(src, dst) {
            return Err(PyRuntimeError::new_err(REENTRANT_WRITE_ERR));
        }
        if src.detached_active.load(Ordering::Acquire) == 0
            && dst.detached_active.load(Ordering::Acquire) == 0
        {
            // SAFETY: `py` proves the GIL is held and both documents have `detached_active == 0`.
            return unsafe { DocLock::try_lock_read_write_gil_fast_raw(src, dst) }
                .map_err(PyRuntimeError::new_err);
        }
        if current_thread_holds_lock(dst.addr()).is_some() {
            return Err(PyRuntimeError::new_err(REENTRANT_WRITE_ERR));
        }
        let d_src = DocLock::enter_detached(src, py)?;
        let d_dst = DocLock::enter_detached(dst, py)?;
        if Arc::as_ptr(dst) < Arc::as_ptr(src) {
            let d = DocLock::write_gil_with_detached(d_dst, py)?;
            let s = DocLock::read_gil_with_detached(d_src, py)?;
            Ok((s, d))
        } else {
            let s = DocLock::read_gil_with_detached(d_src, py)?;
            let d = DocLock::write_gil_with_detached(d_dst, py)?;
            Ok((s, d))
        }
    }

    /// Lock two distinct documents for reading in canonical `Arc` address order
    /// while holding the GIL, using tracked atomic guards whenever either
    /// document has `detached_active > 0`. Nested contended acquisitions that
    /// violate the global ascending lock order fail fast with `RuntimeError`.
    #[inline]
    pub(crate) fn lock_two_read_gil<'a>(
        py: Python<'a>,
        a: &'a Arc<Self>,
        b: &'a Arc<Self>,
    ) -> PyResult<(DocReadGuard<'a, T>, DocReadGuard<'a, T>)>
    where
        T: Send + Sync,
    {
        if a.detached_active.load(Ordering::Acquire) == 0
            && b.detached_active.load(Ordering::Acquire) == 0
        {
            // SAFETY: `py` proves the GIL is held and both documents have `detached_active == 0`.
            return unsafe { DocLock::try_lock_two_read_gil_fast_raw(a, b) }
                .map_err(PyRuntimeError::new_err);
        }
        let d_a = DocLock::enter_detached(a, py)?;
        let d_b = DocLock::enter_detached(b, py)?;
        if Arc::as_ptr(b) < Arc::as_ptr(a) {
            let gb = DocLock::read_gil_with_detached(d_b, py)?;
            let ga = DocLock::read_gil_with_detached(d_a, py)?;
            Ok((ga, gb))
        } else {
            let ga = DocLock::read_gil_with_detached(d_a, py)?;
            let gb = DocLock::read_gil_with_detached(d_b, py)?;
            Ok((ga, gb))
        }
    }

    fn read_gil_with_detached<'a>(
        detached: DetachedDoc<T>,
        py: Python<'a>,
    ) -> PyResult<DocReadGuard<'a, T>>
    where
        T: Send + Sync,
    {
        let addr = detached.arc.addr();
        if current_thread_holds_lock(addr) == Some(true) {
            return Err(PyRuntimeError::new_err(REENTRANT_WRITE_ERR));
        }
        let detached = if detached.arc.try_lock_read_atomic_raw() {
            detached
        } else {
            if !can_block_for_lock(addr) {
                return Err(PyRuntimeError::new_err(NESTED_LOCK_ORDER_ERR));
            }
            py.detach(move || {
                detached.arc.lock_read_slow_raw();
                detached
            })
        };
        let ptr = Arc::as_ptr(&detached.arc);
        record_lock_held(ptr as usize, false);
        Ok(DocReadGuard {
            lock: ptr,
            _detached: Some(detached),
            atomic: true,
            _marker: PhantomData,
        })
    }

    fn write_gil_with_detached<'a>(
        detached: DetachedDoc<T>,
        py: Python<'a>,
    ) -> PyResult<DocWriteGuard<'a, T>>
    where
        T: Send + Sync,
    {
        let addr = detached.arc.addr();
        if current_thread_holds_lock(addr).is_some() {
            return Err(PyRuntimeError::new_err(REENTRANT_WRITE_ERR));
        }
        let detached = if detached.arc.try_lock_write_atomic_raw() {
            detached
        } else {
            if !can_block_for_lock(addr) {
                return Err(PyRuntimeError::new_err(NESTED_LOCK_ORDER_ERR));
            }
            py.detach(move || {
                detached.arc.lock_write_slow_raw();
                detached
            })
        };
        let ptr = Arc::as_ptr(&detached.arc);
        record_lock_held(ptr as usize, true);
        Ok(DocWriteGuard {
            lock: ptr,
            _detached: Some(detached),
            atomic: true,
            _marker: PhantomData,
        })
    }

    /// Prepare a `DetachedDoc` token *before* calling `py.detach(...)`.
    ///
    /// Fails fast with `RuntimeError` if a GIL fast-path borrow is currently
    /// active on this document so off-GIL threads can never overlap with an
    /// active GIL-side borrow.
    #[inline]
    pub(crate) fn enter_detached(arc: &Arc<Self>, _py: Python<'_>) -> PyResult<DetachedDoc<T>> {
        // SAFETY: `_py` proves the GIL is held; `gil_borrows` is only ever
        // accessed while holding the GIL.
        unsafe { DocLock::try_enter_detached_raw(arc) }.map_err(PyRuntimeError::new_err)
    }

    /// Non-blocking atomic read attempt (also handles same-thread re-entrant reads).
    #[inline]
    fn try_lock_read_atomic_raw(&self) -> bool {
        // Re-entrant read on a thread already holding a read guard on this
        // lock (e.g. a `_stream_c14n` callback reading the document): bypass
        // `WRITER_WAITING` so a waiting writer on another thread cannot
        // deadlock the callback.
        let reentrant = current_thread_holds_lock(self.addr()) == Some(false);
        loop {
            let s = self.state.load(Ordering::Relaxed);
            if s >= 0 && (reentrant || (s & WRITER_WAITING) == 0) && (s & READER_MASK) < READER_MASK
            {
                if self
                    .state
                    .compare_exchange_weak(s, s + 1, Ordering::Acquire, Ordering::Relaxed)
                    .is_ok()
                {
                    return true;
                }
                continue;
            }
            return false;
        }
    }

    /// Acquire a read guard using the atomic lock (used by unit tests).
    #[cfg(test)]
    #[inline]
    fn lock_read_atomic(&self) -> DocReadGuard<'_, T> {
        if !self.try_lock_read_atomic_raw() {
            self.lock_read_slow_raw();
        }
        record_lock_held(self.addr(), false);
        DocReadGuard {
            lock: self,
            _detached: None,
            atomic: true,
            _marker: PhantomData,
        }
    }

    #[cold]
    #[inline(never)]
    fn lock_read_slow_raw(&self) {
        loop {
            let s = self.state.load(Ordering::Relaxed);
            if s >= 0 && (s & WRITER_WAITING) == 0 && (s & READER_MASK) < READER_MASK {
                if self
                    .state
                    .compare_exchange_weak(s, s + 1, Ordering::Acquire, Ordering::Relaxed)
                    .is_ok()
                {
                    return;
                }
                continue;
            }
            let guard = self.wait_mu.lock().unwrap_or_else(|e| e.into_inner());
            let s = self.state.load(Ordering::Acquire);
            if s == WRITE_LOCKED || (s & WRITER_WAITING) != 0 || (s & READER_MASK) >= READER_MASK {
                let _guard = self.wait_cv.wait(guard).unwrap_or_else(|e| e.into_inner());
            }
        }
    }

    #[inline]
    fn unlock_read_atomic(&self) {
        let prev = self.state.fetch_sub(1, Ordering::Release);
        if (prev & READER_MASK) == 1 && (prev & WRITER_WAITING) != 0 {
            self.wake_all();
        }
    }

    #[inline]
    fn try_lock_write_atomic_raw(&self) -> bool {
        self.state
            .compare_exchange(0, WRITE_LOCKED, Ordering::Acquire, Ordering::Relaxed)
            .is_ok()
    }

    /// Acquire a write guard using the atomic lock (used by unit tests).
    #[cfg(test)]
    #[inline]
    fn lock_write_atomic(&self) -> DocWriteGuard<'_, T> {
        if !self.try_lock_write_atomic_raw() {
            self.lock_write_slow_raw();
        }
        record_lock_held(self.addr(), true);
        DocWriteGuard {
            lock: self,
            _detached: None,
            atomic: true,
            _marker: PhantomData,
        }
    }

    #[cold]
    #[inline(never)]
    fn lock_write_slow_raw(&self) {
        loop {
            let s = self.state.load(Ordering::Relaxed);
            if s == 0 || s == WRITER_WAITING {
                if self
                    .state
                    .compare_exchange_weak(s, WRITE_LOCKED, Ordering::Acquire, Ordering::Relaxed)
                    .is_ok()
                {
                    return;
                }
                continue;
            }
            if s > 0
                && (s & WRITER_WAITING) == 0
                && self
                    .state
                    .compare_exchange_weak(
                        s,
                        s | WRITER_WAITING,
                        Ordering::Relaxed,
                        Ordering::Relaxed,
                    )
                    .is_err()
            {
                // Retry until `WRITER_WAITING` is actually installed; sleeping
                // with `WRITER_WAITING` clear would cause exiting readers to
                // skip `wake_all()`.
                continue;
            }
            let guard = self.wait_mu.lock().unwrap_or_else(|e| e.into_inner());
            let s = self.state.load(Ordering::Acquire);
            // Only sleep when an active writer holds the lock or at least one
            // actual reader remains with `WRITER_WAITING` set. When `s == WRITER_WAITING`
            // (reader count == 0), the last reader already exited and notified,
            // so we must retry the acquisition CAS rather than sleeping forever.
            if s == WRITE_LOCKED || (s > 0 && (s & READER_MASK) > 0 && (s & WRITER_WAITING) != 0) {
                let _guard = self.wait_cv.wait(guard).unwrap_or_else(|e| e.into_inner());
            }
        }
    }

    #[inline]
    fn unlock_write_atomic(&self) {
        self.state.store(0, Ordering::Release);
        self.wake_all();
    }

    #[cold]
    #[inline(never)]
    fn wake_all(&self) {
        let _guard = self.wait_mu.lock().unwrap_or_else(|e| e.into_inner());
        self.wait_cv.notify_all();
    }
}

// ---------------------------------------------------------------------------
// Fast ASCII NCName & etree key parsing (zero-alloc on borrowed &str)
// ---------------------------------------------------------------------------

static ASCII_NCNAME_START: [bool; 128] = {
    let mut t = [false; 128];
    let mut i = 0usize;
    while i < 128 {
        let b = i as u8;
        t[i] = b.is_ascii_alphabetic() || b == b'_';
        i += 1;
    }
    t
};

static ASCII_NCNAME_CHAR: [bool; 128] = {
    let mut t = [false; 128];
    let mut i = 0usize;
    while i < 128 {
        let b = i as u8;
        t[i] = b.is_ascii_alphanumeric() || b == b'_' || b == b'-' || b == b'.';
        i += 1;
    }
    t
};

/// Fast ASCII check for XML NCName validity.
///
/// Returns `Some(true)`/`Some(false)` for pure-ASCII strings, or `None` when
/// `s` is empty or contains non-ASCII bytes so the caller falls back to full
/// Unicode NCName validation.
#[inline(always)]
pub(crate) fn is_ascii_ncname(s: &str) -> Option<bool> {
    let bytes = s.as_bytes();
    let &first = bytes.first()?;
    if first >= 0x80 {
        return None;
    }
    if !ASCII_NCNAME_START[first as usize] {
        return Some(false);
    }
    for &b in &bytes[1..] {
        if b >= 0x80 {
            return None;
        }
        if !ASCII_NCNAME_CHAR[b as usize] {
            return Some(false);
        }
    }
    Some(true)
}

/// Fast ASCII check for XML 1.0 character compatibility (no NUL or disallowed
/// C0 control characters).
///
/// Returns `Some(true)`/`Some(false)` for pure-ASCII strings, or `None` when
/// `s` contains non-ASCII bytes so the caller falls back to full Unicode validation.
#[inline(always)]
pub(crate) fn is_ascii_xml_compatible(s: &str) -> Option<bool> {
    for &b in s.as_bytes() {
        if b >= 0x80 {
            return None;
        }
        if b < 0x20 && b != b'\t' && b != b'\n' && b != b'\r' {
            return Some(false);
        }
    }
    Some(true)
}

// ---------------------------------------------------------------------------
// Fast zero-alloc ElementPath parser for common find / findall / findtext
// ---------------------------------------------------------------------------

/// Parsed fast-path ElementPath query.
pub(crate) struct FastElementPath<'a> {
    pub(crate) descendants: bool,
    pub(crate) tag_wildcard: bool,
    pub(crate) tag_ns: Option<&'a str>,
    pub(crate) tag_local: &'a str,
    pub(crate) attr: Option<(Option<&'a str>, &'a str, Option<&'a str>)>,
}

/// Parse common single-step ElementPath expressions (no namespaces dict):
/// - `tag`, `{ns}tag`, `{}tag`, `*`
/// - `./tag`, `.//tag`, `.//*`
/// - any of the above followed by `[@attr]`, `[@attr='val']`, `[@attr="val"]`
///
/// Returns `None` for any complex expression so the caller falls back to
/// `ElementPath` with 100% compatibility.
pub(crate) fn parse_fast_element_path<'a>(path: &'a str) -> Option<FastElementPath<'a>> {
    if path.is_empty() || path.starts_with('/') {
        return None;
    }
    let (descendants, rest) = if let Some(r) = path.strip_prefix(".//") {
        (true, r)
    } else if let Some(r) = path.strip_prefix("./") {
        (false, r)
    } else if path.starts_with('.') {
        return None;
    } else {
        (false, path)
    };

    if rest.is_empty() {
        return None;
    }

    // Split optional `[...]` predicate (only one trailing predicate supported).
    let (tag_part, pred_part) = if let Some(lb) = rest.find('[') {
        if !rest.ends_with(']') {
            return None;
        }
        let inner = &rest[lb + 1..rest.len() - 1];
        if inner.contains('[') || inner.contains(']') {
            return None;
        }
        (&rest[..lb], Some(inner))
    } else {
        (rest, None)
    };

    // Parse tag part: `*`, `{ns}local`, `{}local`, or bare `local` (no `/`, no `:`, no `*` in Clark).
    // Reject empty `tag_part` (e.g. predicate-only `[@id]`, `./[@id]`, `.//[@id]`)
    // and special navigation tokens (`.` / `..`) so ElementPath handles them.
    let (tag_wildcard, tag_ns, tag_local) = if tag_part == "*" {
        (true, None, "")
    } else if let Some(after_lbrace) = tag_part.strip_prefix('{') {
        let rb = after_lbrace.find('}')?;
        let ns = &after_lbrace[..rb];
        let local = &after_lbrace[rb + 1..];
        if ns == "*" || !is_valid_fast_local_name(local) {
            return None;
        }
        (false, if ns.is_empty() { None } else { Some(ns) }, local)
    } else {
        if !is_valid_fast_local_name(tag_part) {
            return None;
        }
        (false, None, tag_part)
    };

    // Parse optional attribute predicate: `@attr` or `@attr='val'` or `@attr="val"`.
    let attr = match pred_part {
        None => None,
        Some(pred) => {
            let p = pred.trim();
            let after_at = p.strip_prefix('@')?;
            if let Some(eq) = after_at.find('=') {
                // Reject `!=` (and any non-equality operator ending before `=`)
                // so ElementPath handles inequality predicates.
                let before_eq = &after_at[..eq];
                if before_eq.ends_with('!') {
                    return None;
                }
                let akey = before_eq.trim_end();
                let aval_raw = after_at[eq + 1..].trim_start();
                let quote = *aval_raw.as_bytes().first()?;
                if (quote != b'\'' && quote != b'"')
                    || aval_raw.len() < 2
                    || *aval_raw.as_bytes().last()? != quote
                {
                    return None;
                }
                let aval = &aval_raw[1..aval_raw.len() - 1];
                if aval.as_bytes().contains(&quote) {
                    return None;
                }
                let (ans, alocal) = split_fast_attr_key(akey)?;
                Some((ans, alocal, Some(aval)))
            } else {
                let (ans, alocal) = split_fast_attr_key(after_at)?;
                Some((ans, alocal, None))
            }
        }
    };

    Some(FastElementPath {
        descendants,
        tag_wildcard,
        tag_ns,
        tag_local,
        attr,
    })
}

/// True when `local` is a non-empty local name suitable for the ElementPath fast
/// path (ASCII NCName, or non-ASCII without ElementPath/operator syntax chars).
#[inline]
fn is_valid_fast_local_name(local: &str) -> bool {
    if local.is_empty() {
        return false;
    }
    match is_ascii_ncname(local) {
        Some(valid) => valid,
        None => !local.bytes().any(|b| {
            b.is_ascii_whitespace()
                || matches!(
                    b,
                    b'/' | b':' | b'*' | b'{' | b'}' | b'!' | b'=' | b'<' | b'>' | b'[' | b']'
                )
        }),
    }
}

/// Split a fast-path attribute key (`attr`, `{}attr`, or `{ns}attr`) into
/// `(namespace_uri, local_name)`, returning `None` for wildcards, prefixed keys,
/// or non-NCName tokens (such as `status!` from `!=` predicates).
fn split_fast_attr_key(key: &str) -> Option<(Option<&str>, &str)> {
    if key.is_empty() || key.contains(char::is_whitespace) {
        return None;
    }
    if let Some(after) = key.strip_prefix('{') {
        let rb = after.find('}')?;
        let ns = &after[..rb];
        let local = &after[rb + 1..];
        if ns == "*" || !is_valid_fast_local_name(local) {
            return None;
        }
        Some((if ns.is_empty() { None } else { Some(ns) }, local))
    } else {
        if !is_valid_fast_local_name(key) {
            return None;
        }
        Some((None, key))
    }
}

/// Parse and validate a borrowed Clark (`{uri}local`) or bare etree attribute/tag
/// key without allocating, delegating non-ASCII inputs to the slow-path validators.
pub(crate) fn validate_key_borrowed(
    value: &str,
    validate_ncname_slow: impl Fn(&str, &str) -> PyResult<()>,
    check_xml_slow: impl Fn(&str) -> PyResult<()>,
) -> PyResult<(Option<&str>, &str)> {
    if let Some(rest) = value.strip_prefix('{') {
        let Some((uri, local)) = rest.split_once('}') else {
            return Err(PyValueError::new_err(format!(
                "Invalid etree key {:?}",
                value
            )));
        };
        match is_ascii_xml_compatible(uri) {
            Some(true) => {}
            Some(false) => {
                return Err(PyValueError::new_err(
                    "All strings must be XML compatible: Unicode or ASCII, no NULL bytes or control characters",
                ));
            }
            None => check_xml_slow(uri)?,
        }
        match is_ascii_ncname(local) {
            Some(true) => {}
            Some(false) => {
                return Err(PyValueError::new_err(format!(
                    "Invalid etree key name: {:?}",
                    local
                )));
            }
            None => validate_ncname_slow(local, "etree key")?,
        }
        Ok((if uri.is_empty() { None } else { Some(uri) }, local))
    } else {
        match is_ascii_ncname(value) {
            Some(true) => Ok((None, value)),
            Some(false) => Err(PyValueError::new_err(format!(
                "Invalid etree key name: {:?}",
                value
            ))),
            None => {
                validate_ncname_slow(value, "etree key")?;
                Ok((None, value))
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Predicate-only paths, dot navigation, and inequality (`!=`) predicates
    /// must return `None` so ElementPath handles them.
    #[test]
    fn fast_element_path_rejects_empty_tags_and_inequality() {
        for fallback_path in [
            "",
            "[@id]",
            "[@id='1']",
            "./[@id]",
            ".//[@id]",
            "./.",
            "./..",
            "item[@status!='disabled']",
            ".//item[@status!='disabled']",
            "{urn:x}item[@status!=\"disabled\"]",
            "item[@a='1' and @b='2']",
        ] {
            assert!(
                parse_fast_element_path(fallback_path).is_none(),
                "expected fallback (None) for {fallback_path:?}"
            );
        }

        let parsed = parse_fast_element_path(".//item[@status='active']").expect("fast path");
        assert!(parsed.descendants);
        assert!(!parsed.tag_wildcard);
        assert_eq!(parsed.tag_ns, None);
        assert_eq!(parsed.tag_local, "item");
        assert_eq!(parsed.attr, Some((None, "status", Some("active"))));
    }

    /// Stress multi-reader + writer contention on `DocLock`'s atomic path to
    /// verify `lock_write_slow_raw` never loses a wakeup when the `WRITER_WAITING`
    /// CAS races with concurrent readers.
    #[test]
    fn doc_lock_multi_reader_writer_never_loses_wakeup() {
        let lock = Arc::new(DocLock::new(0usize));
        let mut handles = Vec::new();
        for _ in 0..4 {
            let l = Arc::clone(&lock);
            handles.push(std::thread::spawn(move || {
                for _ in 0..2_000 {
                    let g = l.lock_read_atomic();
                    let _ = *g;
                }
            }));
        }
        for _ in 0..2 {
            let l = Arc::clone(&lock);
            handles.push(std::thread::spawn(move || {
                for _ in 0..500 {
                    let mut g = l.lock_write_atomic();
                    *g += 1;
                }
            }));
        }
        for h in handles {
            h.join().expect("thread finished without deadlock");
        }
        assert_eq!(*lock.lock_read_atomic(), 1_000);
    }

    /// Regression test: if the last reader exits after `WRITER_WAITING` is
    /// installed (leaving `state == WRITER_WAITING` with zero readers and no
    /// remaining notifier), `lock_write_slow_raw` must immediately acquire the
    /// write lock instead of sleeping forever.
    #[test]
    fn doc_lock_writer_does_not_sleep_when_state_is_writer_waiting() {
        let lock = Arc::new(DocLock::new(42usize));
        lock.state.store(WRITER_WAITING, Ordering::Release);
        let l = Arc::clone(&lock);
        let (tx, rx) = std::sync::mpsc::channel();
        let handle = std::thread::spawn(move || {
            let mut g = l.lock_write_atomic();
            *g = 99;
            let _ = tx.send(());
        });
        rx.recv_timeout(std::time::Duration::from_secs(2))
            .expect("writer must not sleep forever when state == WRITER_WAITING");
        handle.join().unwrap();
        assert_eq!(*lock.lock_read_atomic(), 99);
    }

    /// Regression test: `validate_utf8_fast` must report the exact full-buffer
    /// `valid_up_to()` byte offset on invalid UTF-8, matching `std::str::from_utf8`
    /// even when the invalid byte occurs after >=64 ASCII bytes (AVX2 path).
    #[test]
    fn validate_utf8_fast_preserves_full_buffer_error_offset() {
        for prefix_len in [0usize, 1, 31, 32, 63, 64, 65, 100] {
            let mut buf = vec![b'a'; prefix_len];
            buf.push(0xFF);
            buf.extend_from_slice(b"tail");
            let expected = std::str::from_utf8(&buf).unwrap_err().valid_up_to();
            let actual = validate_utf8_fast(&buf).unwrap_err().valid_up_to();
            assert_eq!(
                actual, expected,
                "offset mismatch for prefix_len={prefix_len}"
            );
        }

        // Valid multi-byte UTF-8 followed by >64 ASCII bytes and an invalid byte.
        let mut mixed = b"<r>\xc3\xa9".to_vec();
        mixed.extend(std::iter::repeat_n(b'x', 70));
        mixed.push(0xFF);
        let expected = std::str::from_utf8(&mixed).unwrap_err().valid_up_to();
        let actual = validate_utf8_fast(&mixed).unwrap_err().valid_up_to();
        assert_eq!(actual, expected);
    }

    fn detached_for_test<T>(arc: &Arc<DocLock<T>>) -> DetachedDoc<T> {
        arc.detached_active.fetch_add(1, Ordering::AcqRel);
        DetachedDoc {
            arc: Arc::clone(arc),
        }
    }

    /// Regression test: nested out-of-order acquisitions fail fast when
    /// contended (preventing cross-document deadlocks) but still succeed
    /// immediately when uncontended.
    #[test]
    fn doc_lock_nested_out_of_order_contended_fails_fast() {
        let a = Arc::new(DocLock::new(1usize));
        let b = Arc::new(DocLock::new(1usize));
        let (low, high) = if Arc::as_ptr(&a) < Arc::as_ptr(&b) {
            (a, b)
        } else {
            (b, a)
        };

        // Uncontended out-of-order nested read and write both succeed immediately.
        {
            let d_high = detached_for_test(&high);
            let _gh = d_high.try_read().expect("uncontended high read");
            let d_low = detached_for_test(&low);
            {
                let gl = d_low.try_read().expect("uncontended out-of-order read");
                assert_eq!(*gl, 1);
            }
            {
                let mut gl = d_low.try_write().expect("uncontended out-of-order write");
                *gl = 10;
            }
        }

        // Contended out-of-order write fails fast when another thread reads `low`.
        let low_bg = Arc::clone(&low);
        let (locked_tx, locked_rx) = std::sync::mpsc::channel();
        let (release_tx, release_rx) = std::sync::mpsc::channel();
        let reader_thread = std::thread::spawn(move || {
            let d = detached_for_test(&low_bg);
            let _g = d.try_read().unwrap();
            let _ = locked_tx.send(());
            let _ = release_rx.recv();
        });
        locked_rx.recv().unwrap();
        {
            let d_high = detached_for_test(&high);
            let _gh = d_high.try_read().unwrap();
            let d_low = detached_for_test(&low);
            let err = d_low
                .try_write()
                .err()
                .expect("contended out-of-order write must fail fast");
            assert_eq!(err, NESTED_LOCK_ORDER_ERR);
        }
        let _ = release_tx.send(());
        reader_thread.join().unwrap();

        // Contended out-of-order read fails fast when another thread writes `low`.
        let low_bg2 = Arc::clone(&low);
        let (locked_tx2, locked_rx2) = std::sync::mpsc::channel();
        let (release_tx2, release_rx2) = std::sync::mpsc::channel();
        let writer_thread = std::thread::spawn(move || {
            let d = detached_for_test(&low_bg2);
            let _g = d.try_write().unwrap();
            let _ = locked_tx2.send(());
            let _ = release_rx2.recv();
        });
        locked_rx2.recv().unwrap();
        {
            let d_high = detached_for_test(&high);
            let _gh = d_high.try_read().unwrap();
            let d_low = detached_for_test(&low);
            let err = d_low
                .try_read()
                .err()
                .expect("contended out-of-order read must fail fast");
            assert_eq!(err, NESTED_LOCK_ORDER_ERR);
        }
        let _ = release_tx2.send(());
        writer_thread.join().unwrap();
    }

    /// Regression test: two threads holding opposite read locks and trying to
    /// acquire write access to each other's lock never deadlock: the ascending
    /// thread waits safely while the descending thread fails fast and unwinds.
    #[test]
    fn doc_lock_two_thread_opposite_nested_write_never_deadlocks() {
        let a = Arc::new(DocLock::new(0usize));
        let b = Arc::new(DocLock::new(0usize));
        let (low, high) = if Arc::as_ptr(&a) < Arc::as_ptr(&b) {
            (a, b)
        } else {
            (b, a)
        };
        let barrier = Arc::new(std::sync::Barrier::new(2));

        let low1 = Arc::clone(&low);
        let high1 = Arc::clone(&high);
        let bar1 = Arc::clone(&barrier);
        let t1 = std::thread::spawn(move || {
            let dl = detached_for_test(&low1);
            let _gl = dl.try_read().unwrap();
            bar1.wait();
            let dh = detached_for_test(&high1);
            let mut gh = dh.try_write().expect("ascending nested write must succeed");
            *gh = 77;
        });

        let low2 = Arc::clone(&low);
        let high2 = Arc::clone(&high);
        let bar2 = Arc::clone(&barrier);
        let t2 = std::thread::spawn(move || {
            let dh = detached_for_test(&high2);
            let _gh = dh.try_read().unwrap();
            bar2.wait();
            let dl = detached_for_test(&low2);
            dl.try_write().err()
        });

        t1.join().expect("ascending thread completed");
        let t2_err = t2.join().expect("descending thread completed");
        assert_eq!(t2_err, Some(NESTED_LOCK_ORDER_ERR));
        assert_eq!(*high.lock_read_atomic(), 77);
    }

    /// Regression test: GIL fast-path borrows are tracked so conflicting
    /// re-entrant borrows (e.g., write during read, read/write during write, or
    /// `enter_detached` during any active fast borrow) fail fast without UB.
    #[test]
    fn doc_lock_gil_fast_path_tracks_borrows_and_rejects_conflicts() {
        let a = Arc::new(DocLock::new(10usize));
        let b = Arc::new(DocLock::new(20usize));

        // Nested fast reads succeed; conflicting fast write and enter_detached fail.
        {
            let r1 = unsafe { a.try_read_gil_fast_raw() }.expect("first fast read");
            let r2 = unsafe { a.try_read_gil_fast_raw() }.expect("nested fast read");
            assert_eq!(*r1, 10);
            assert_eq!(*r2, 10);
            assert_eq!(
                unsafe { a.try_write_gil_fast_raw() }.err(),
                Some(REENTRANT_WRITE_ERR)
            );
            assert_eq!(
                unsafe { DocLock::try_enter_detached_raw(&a) }.err(),
                Some(REENTRANT_BORROW_ERR)
            );
            assert_eq!(a.detached_active.load(Ordering::Acquire), 0);
            drop(r2);
            // Still one active reader.
            assert_eq!(
                unsafe { a.try_write_gil_fast_raw() }.err(),
                Some(REENTRANT_WRITE_ERR)
            );
            drop(r1);
        }

        // Fast write rejects concurrent fast read, fast write, and enter_detached.
        {
            let mut w = unsafe { a.try_write_gil_fast_raw() }.expect("fast write after reads drop");
            *w = 11;
            assert_eq!(
                unsafe { a.try_read_gil_fast_raw() }.err(),
                Some(REENTRANT_BORROW_ERR)
            );
            assert_eq!(
                unsafe { a.try_write_gil_fast_raw() }.err(),
                Some(REENTRANT_WRITE_ERR)
            );
            assert_eq!(
                unsafe { DocLock::try_enter_detached_raw(&a) }.err(),
                Some(REENTRANT_BORROW_ERR)
            );
            assert_eq!(a.detached_active.load(Ordering::Acquire), 0);
        }

        // Multi-doc fast-path helpers reject same-doc read/write and conflicting
        // borrows without leaking any counter increments.
        assert_eq!(
            unsafe { DocLock::try_lock_read_write_gil_fast_raw(&a, &a) }.err(),
            Some(REENTRANT_WRITE_ERR)
        );
        {
            let _rb = unsafe { b.try_read_gil_fast_raw() }.expect("read b");
            assert_eq!(
                unsafe { DocLock::try_lock_read_write_gil_fast_raw(&a, &b) }.err(),
                Some(REENTRANT_WRITE_ERR)
            );
            // `a` must not have a leaked borrow count after failure on `b`.
            let mut wa = unsafe { a.try_write_gil_fast_raw() }.expect("a still unborrowed");
            *wa = 12;
        }
        {
            let (ra1, ra2) =
                unsafe { DocLock::try_lock_two_read_gil_fast_raw(&a, &a) }.expect("same-doc 2x read");
            assert_eq!(*ra1, 12);
            assert_eq!(*ra2, 12);
            assert_eq!(
                unsafe { a.try_write_gil_fast_raw() }.err(),
                Some(REENTRANT_WRITE_ERR)
            );
            drop(ra1);
            assert_eq!(
                unsafe { a.try_write_gil_fast_raw() }.err(),
                Some(REENTRANT_WRITE_ERR)
            );
            drop(ra2);
        }

        // Once all fast borrows drop, enter_detached succeeds normally.
        let detached = unsafe { DocLock::try_enter_detached_raw(&a) }.expect("enter_detached");
        assert_eq!(a.detached_active.load(Ordering::Acquire), 1);
        assert_eq!(*detached.try_read().unwrap(), 12);
        drop(detached);
        assert_eq!(a.detached_active.load(Ordering::Acquire), 0);
    }
}
