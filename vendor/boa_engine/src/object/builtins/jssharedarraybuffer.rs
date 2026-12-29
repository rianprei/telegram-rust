//! A Rust API wrapper for Boa's `SharedArrayBuffer` Builtin ECMAScript Object
use crate::{
    builtins::array_buffer::SharedArrayBuffer, error::JsNativeError, object::JsObject,
    value::TryFromJs, Context, JsResult, JsValue,
};
use boa_gc::{Finalize, Trace};
use std::{
    any::Any,
    ops::Deref,
    sync::{
        atomic::{AtomicUsize, Ordering},
        Arc,
    },
    time::Duration,
};

/// telegram-rust patch: result of host `wait_i32`/`wait_i64`.
/// Also available as `boa_engine::builtins::array_buffer::SharedWaitResult`.
pub use crate::builtins::array_buffer::SharedWaitResult;

/// telegram-rust patch: wakes and removes every futex waiter registered by
/// `thread_id` (JS `Atomics.wait` or host wait, on any buffer), returning
/// how many were woken. For Worker termination.
pub fn wake_thread_waits(thread_id: std::thread::ThreadId) -> u64 {
    SharedArrayBuffer::wake_thread_waits(thread_id)
}

/// `JsSharedArrayBuffer` provides a wrapper for Boa's implementation of the ECMAScript `ArrayBuffer` object
#[derive(Debug, Clone, Trace, Finalize)]
#[boa_gc(unsafe_no_drop)]
pub struct JsSharedArrayBuffer {
    inner: JsObject<SharedArrayBuffer>,
}

impl From<JsSharedArrayBuffer> for JsObject<SharedArrayBuffer> {
    #[inline]
    fn from(value: JsSharedArrayBuffer) -> Self {
        value.inner
    }
}

impl From<JsObject<SharedArrayBuffer>> for JsSharedArrayBuffer {
    #[inline]
    fn from(value: JsObject<SharedArrayBuffer>) -> Self {
        JsSharedArrayBuffer { inner: value }
    }
}

impl JsSharedArrayBuffer {
    /// Creates a new [`JsSharedArrayBuffer`] with `byte_length` bytes of allocated space.
    #[inline]
    pub fn new(byte_length: usize, context: &mut Context) -> JsResult<Self> {
        let inner = SharedArrayBuffer::allocate(
            &context
                .intrinsics()
                .constructors()
                .shared_array_buffer()
                .constructor()
                .into(),
            byte_length as u64,
            None,
            context,
        )?;

        Ok(Self { inner })
    }

    /// Creates a [`JsSharedArrayBuffer`] from a shared raw buffer.
    #[inline]
    pub fn from_buffer(buffer: SharedArrayBuffer, context: &mut Context) -> Self {
        let proto = context
            .intrinsics()
            .constructors()
            .shared_array_buffer()
            .prototype();

        let inner = JsObject::new(context.root_shape(), proto, buffer);

        Self { inner }
    }

    /// Creates a [`JsSharedArrayBuffer`] from a [`JsObject`], throwing a `TypeError` if the object
    /// is not a shared array buffer.
    ///
    /// This does not clone the fields of the shared array buffer, it only does a shallow clone of
    /// the object.
    #[inline]
    pub fn from_object(object: JsObject) -> JsResult<Self> {
        object
            .downcast::<SharedArrayBuffer>()
            .map(|inner| Self { inner })
            .map_err(|_| {
                JsNativeError::typ()
                    .with_message("object is not a SharedArrayBuffer")
                    .into()
            })
    }

    /// Returns the byte length of the array buffer.
    #[inline]
    #[must_use]
    pub fn byte_length(&self) -> usize {
        self.borrow().data.len(Ordering::SeqCst)
    }

    /// Gets the raw buffer of this `JsSharedArrayBuffer`.
    #[inline]
    #[must_use]
    pub fn inner(&self) -> SharedArrayBuffer {
        self.borrow().data.clone()
    }

    // ---- telegram-rust patch: host API (external backing + futex) ----
    // See `PATCH-TELEGRAM.md`. All of these delegate to `SharedArrayBuffer`.

    /// Creates a growable `JsSharedArrayBuffer` aliasing host-owned memory
    /// (e.g. a WASM linear-memory `mmap`).
    ///
    /// # Safety
    ///
    /// Same contract as `SharedArrayBuffer::from_external`: `ptr` must be
    /// `u64`-aligned and valid for `max_len` bytes while `owner` is alive
    /// (the buffer keeps `owner` alive), tolerate concurrent atomic access
    /// below `current_len`, and `on_grow` must commit `[current, new_len)`
    /// before returning.
    pub unsafe fn from_external(
        ptr: *mut u8,
        max_len: usize,
        current_len: Arc<AtomicUsize>,
        owner: Arc<dyn Any + Send + Sync>,
        on_grow: Option<Arc<dyn Fn(usize) + Send + Sync>>,
        context: &mut Context,
    ) -> Self {
        // SAFETY: forwarded from this function's own safety contract.
        let buffer =
            unsafe { SharedArrayBuffer::from_external(ptr, max_len, current_len, owner, on_grow) };
        Self::from_buffer(buffer, context)
    }

    /// Pointer to the backing store, `u64`-aligned, valid for
    /// [`max_byte_length`](Self::max_byte_length) bytes while alive.
    #[inline]
    #[must_use]
    pub fn as_ptr(&self) -> *const u8 {
        self.borrow().data.as_ptr()
    }

    /// Maximum byte length (`maxByteLength`).
    #[inline]
    #[must_use]
    pub fn max_byte_length(&self) -> usize {
        self.borrow().data.max_byte_length()
    }

    /// Grows to `new_len` (host `on_grow` hook included); `false` for
    /// fixed-length, shrink or `new_len > maxByteLength`.
    #[inline]
    pub fn grow_to(&self, new_len: usize) -> bool {
        self.borrow().data.grow_to(new_len)
    }

    /// Host `Atomics.wait` on an i32 at byte `offset`, same futex registry
    /// as JS. See `SharedArrayBuffer::wait_i32`.
    ///
    /// # Errors
    ///
    /// Misaligned/out-of-bounds `offset`, or poisoned futex registry.
    #[inline]
    pub fn wait_i32(
        &self,
        offset: usize,
        expected: i32,
        timeout: Option<Duration>,
    ) -> Result<SharedWaitResult, String> {
        self.inner().wait_i32(offset, expected, timeout)
    }

    /// Host `Atomics.wait` on an i64 at byte `offset`, same futex registry
    /// as JS. See `SharedArrayBuffer::wait_i64`.
    ///
    /// # Errors
    ///
    /// Misaligned/out-of-bounds `offset`, or poisoned futex registry.
    #[inline]
    pub fn wait_i64(
        &self,
        offset: usize,
        expected: i64,
        timeout: Option<Duration>,
    ) -> Result<SharedWaitResult, String> {
        self.inner().wait_i64(offset, expected, timeout)
    }

    /// Host `Atomics.notify` at byte `offset`: wakes at most `count`
    /// waiters (JS or host), returns how many were woken.
    #[inline]
    pub fn notify(&self, offset: usize, count: u64) -> u64 {
        self.inner().notify(offset, count)
    }

    /// Wakes/removes every waiter of `thread_id`; see
    /// [`wake_thread_waits`].
    #[inline]
    pub fn wake_thread_waits(thread_id: std::thread::ThreadId) -> u64 {
        SharedArrayBuffer::wake_thread_waits(thread_id)
    }
}

impl From<JsSharedArrayBuffer> for JsObject {
    #[inline]
    fn from(o: JsSharedArrayBuffer) -> Self {
        o.inner.upcast()
    }
}

impl From<JsSharedArrayBuffer> for JsValue {
    #[inline]
    fn from(o: JsSharedArrayBuffer) -> Self {
        o.inner.upcast().into()
    }
}

impl Deref for JsSharedArrayBuffer {
    type Target = JsObject<SharedArrayBuffer>;

    #[inline]
    fn deref(&self) -> &Self::Target {
        &self.inner
    }
}

impl TryFromJs for JsSharedArrayBuffer {
    fn try_from_js(value: &JsValue, _context: &mut Context) -> JsResult<Self> {
        match value {
            JsValue::Object(o) => Self::from_object(o.clone()),
            _ => Err(JsNativeError::typ()
                .with_message("value is not a SharedArrayBuffer object")
                .into()),
        }
    }
}
