#![allow(unstable_name_collisions)]

use std::{
    alloc,
    any::Any,
    fmt,
    ops::Deref,
    sync::{
        atomic::{AtomicUsize, Ordering},
        Arc,
    },
    time::Duration,
};

use boa_profiler::Profiler;
use portable_atomic::AtomicU8;

use boa_gc::{Finalize, Trace};
use sptr::Strict;

use crate::{
    builtins::{Array, BuiltInBuilder, BuiltInConstructor, BuiltInObject, IntrinsicObject},
    context::intrinsics::{Intrinsics, StandardConstructor, StandardConstructors},
    js_string,
    object::internal_methods::get_prototype_from_constructor,
    property::Attribute,
    realm::Realm,
    string::StaticJsStrings,
    Context, JsArgs, JsData, JsNativeError, JsObject, JsResult, JsString, JsSymbol, JsValue,
};

use super::{get_max_byte_len, utils::copy_shared_to_shared};

/// The internal representation of a `SharedArrayBuffer` object.
///
/// This struct implements `Send` and `Sync`, meaning it can be shared between threads
/// running different JS code at the same time.
#[derive(Debug, Clone, Trace, Finalize, JsData)]
pub struct SharedArrayBuffer {
    // Shared buffers cannot be detached.
    #[unsafe_ignore_trace]
    data: Arc<Inner>,
}

/// Backing store of a [`SharedArrayBuffer`]: either owned by Boa or external
/// memory owned by the host (telegram-rust patch, see `PATCH-TELEGRAM.md`).
///
/// Dereferences to the full `maxByteLength` slice of atomic bytes; the
/// current (growable) length lives in [`Inner::current_len`].
pub(crate) enum SharedBytes {
    /// Buffer allocated and owned by Boa.
    Owned(Box<[AtomicU8]>),
    /// Host-owned memory (e.g. a WASM linear-memory `mmap`) aliased as the
    /// shared buffer. `_owner` keeps the mapping alive for as long as any
    /// clone of the buffer exists.
    External {
        ptr: *mut AtomicU8,
        len: usize,
        _owner: Arc<dyn Any + Send + Sync>,
    },
}

// SAFETY: the external pointer is only ever accessed through `AtomicU8`
// operations (same discipline as the owned allocation), and `_owner`
// guarantees the memory stays mapped while this value is alive. The caller
// of `SharedArrayBuffer::from_external` guarantees validity/alignment.
unsafe impl Send for SharedBytes {}
// SAFETY: see `Send` impl above.
unsafe impl Sync for SharedBytes {}

impl Default for SharedBytes {
    fn default() -> Self {
        Self::Owned(Box::default())
    }
}

impl fmt::Debug for SharedBytes {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Owned(buf) => f.debug_tuple("Owned").field(&buf.len()).finish(),
            Self::External { ptr, len, .. } => f
                .debug_struct("External")
                .field("ptr", ptr)
                .field("len", len)
                .finish(),
        }
    }
}

impl Deref for SharedBytes {
    type Target = [AtomicU8];

    fn deref(&self) -> &[AtomicU8] {
        match self {
            Self::Owned(buf) => buf,
            // SAFETY: `from_external` requires `ptr` valid for `len` bytes
            // while `_owner` is alive, and `_owner` is stored here.
            Self::External { ptr, len, .. } => unsafe { std::slice::from_raw_parts(*ptr, *len) },
        }
    }
}

/// Result of a host-side futex wait (`wait_i32`/`wait_i64`), mirroring the
/// JS `Atomics.wait` return strings `"ok"` / `"not-equal"` / `"timed-out"`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum SharedWaitResult {
    /// Woken by `notify` (JS `Atomics.notify`, host `notify`, or
    /// `wake_thread_waits`).
    Ok,
    /// The value at the offset differed from the expected value; no wait.
    NotEqual,
    /// The timeout elapsed without a notify.
    TimedOut,
}

struct Inner {
    // Technically we should have an `[[ArrayBufferData]]` internal slot,
    // `[[ArrayBufferByteLengthData]]` and `[[ArrayBufferMaxByteLength]]` slots for growable arrays
    // or `[[ArrayBufferByteLength]]` for fixed arrays, but we can save some work
    // by just using this representation instead.
    //
    // The maximum buffer length is represented by `buffer.len()`, and `current_len` has the current
    // buffer length, or `None` if this is a fixed buffer; in this case, `buffer.len()` will be
    // the true length of the buffer.
    //
    // telegram-rust patch: `current_len` is an `Arc` so the host (WASM
    // memory) can share/observe the exact same length cell, and `on_grow`
    // lets the host commit pages before the length becomes visible.
    buffer: SharedBytes,
    current_len: Option<Arc<AtomicUsize>>,
    on_grow: Option<Arc<dyn Fn(usize) + Send + Sync>>,
}

impl Default for Inner {
    fn default() -> Self {
        Self {
            buffer: SharedBytes::default(),
            current_len: None,
            on_grow: None,
        }
    }
}

impl fmt::Debug for Inner {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Inner")
            .field("buffer", &self.buffer)
            .field("current_len", &self.current_len)
            .field("on_grow", &self.on_grow.as_ref().map(|_| "<fn>"))
            .finish()
    }
}

impl Inner {
    /// Monotonic grow shared by JS `SharedArrayBuffer.prototype.grow` and
    /// the host `grow_to`. Calls `on_grow(new_len)` (host page commit)
    /// BEFORE the length CAS publishes the new length. Returns `false` for
    /// fixed-length buffers, shrink attempts and `new_len > maxByteLength`.
    fn grow_to(&self, new_len: usize) -> bool {
        let Some(atomic_len) = &self.current_len else {
            return false;
        };
        if new_len > self.buffer.len() {
            return false;
        }
        let mut current = atomic_len.load(Ordering::SeqCst);
        loop {
            if new_len < current {
                return false;
            }
            if new_len == current {
                return true;
            }
            if let Some(on_grow) = &self.on_grow {
                on_grow(new_len);
            }
            // SEQ-CST: readers of the buffer also use SEQ-CST operations.
            match atomic_len.compare_exchange(current, new_len, Ordering::SeqCst, Ordering::SeqCst)
            {
                Ok(_) => return true,
                Err(actual) => current = actual,
            }
        }
    }
}

impl SharedArrayBuffer {
    /// Creates a `SharedArrayBuffer` with an empty buffer.
    #[must_use]
    pub fn empty() -> Self {
        Self {
            data: Arc::default(),
        }
    }

    /// Gets the length of this `SharedArrayBuffer`.
    pub(crate) fn len(&self, ordering: Ordering) -> usize {
        self.data
            .current_len
            .as_ref()
            .map_or_else(|| self.data.buffer.len(), |len| len.load(ordering))
    }

    /// Gets the inner bytes of this `SharedArrayBuffer`.
    pub(crate) fn bytes(&self, ordering: Ordering) -> &[AtomicU8] {
        &self.data.buffer[..self.len(ordering)]
    }

    /// Gets the inner data of the buffer without accessing the current atomic length.
    #[track_caller]
    pub(crate) fn bytes_with_len(&self, len: usize) -> &[AtomicU8] {
        &self.data.buffer[..len]
    }

    /// Gets a pointer to the internal shared buffer.
    ///
    /// The pointer is aligned to `u64` and valid for
    /// [`max_byte_length`](Self::max_byte_length) bytes while this
    /// `SharedArrayBuffer` (or any clone) is alive. Only the first
    /// [`byte_length`](Self::byte_length) bytes are currently exposed to JS;
    /// the rest may be uncommitted host pages until a grow.
    #[must_use]
    pub fn as_ptr(&self) -> *const u8 {
        (*self.data.buffer).as_ptr().cast::<u8>()
    }

    pub(crate) fn is_fixed_len(&self) -> bool {
        self.data.current_len.is_none()
    }

    // ---- telegram-rust patch: host API (external backing + futex) ----
    // See `PATCH-TELEGRAM.md`. JS-visible behaviour is unchanged.

    /// Creates a growable `SharedArrayBuffer` aliasing host-owned memory
    /// (e.g. a WASM linear-memory `mmap`), so JS typed arrays, JS
    /// `Atomics.*` and the host all observe the same bytes.
    ///
    /// `current_len` is the shared length cell: JS `byteLength` reads it
    /// (SeqCst) and JS `grow`/`grow_to` CAS it monotonically up to
    /// `max_len`. `on_grow(new_len)`, when present, is called before the
    /// length is published so the host can commit pages; it must be
    /// idempotent and monotonic (it may be called for a length that loses
    /// a concurrent grow race, and more than once for the same length).
    ///
    /// # Safety
    ///
    /// - `ptr` must be aligned to `u64` and valid for reads/writes of
    ///   `max_len` bytes for as long as `owner` is alive; `owner` is kept
    ///   alive by every clone of the returned buffer, so dropping the
    ///   host's own handle is fine as long as the mapping's lifetime is
    ///   tied to `owner`.
    /// - The memory must tolerate concurrent atomic access from other
    ///   threads at any offset `< current_len` (it is exposed to JS as
    ///   shared memory). Bytes in `[current_len, max_len)` are only touched
    ///   after a grow publishes them, but `on_grow` must make them valid
    ///   before returning.
    /// - `current_len` must initially hold a value `<= max_len` and only
    ///   ever grow monotonically (host writes must follow the same rule).
    pub unsafe fn from_external(
        ptr: *mut u8,
        max_len: usize,
        current_len: Arc<AtomicUsize>,
        owner: Arc<dyn Any + Send + Sync>,
        on_grow: Option<Arc<dyn Fn(usize) + Send + Sync>>,
    ) -> Self {
        assert_eq!(
            ptr.addr() % align_of::<u64>(),
            0,
            "external SharedArrayBuffer pointer must be u64-aligned"
        );
        assert!(
            max_len == 0 || !ptr.is_null(),
            "external SharedArrayBuffer pointer must not be null"
        );
        debug_assert!(current_len.load(Ordering::SeqCst) <= max_len);
        Self {
            data: Arc::new(Inner {
                buffer: SharedBytes::External {
                    ptr: ptr.cast::<AtomicU8>(),
                    len: max_len,
                    _owner: owner,
                },
                current_len: Some(current_len),
                on_grow,
            }),
        }
    }

    /// Maximum byte length (`maxByteLength`): the full backing size.
    #[must_use]
    pub fn max_byte_length(&self) -> usize {
        self.data.buffer.len()
    }

    /// Current byte length (`byteLength`), loaded SeqCst.
    #[must_use]
    pub fn byte_length(&self) -> usize {
        self.len(Ordering::SeqCst)
    }

    /// Grows the buffer to `new_len`, exactly like JS
    /// `SharedArrayBuffer.prototype.grow` (including the `on_grow` host
    /// commit hook). Returns `false` — changing nothing — for fixed-length
    /// buffers, shrink attempts and `new_len > maxByteLength`.
    pub fn grow_to(&self, new_len: usize) -> bool {
        self.data.grow_to(new_len)
    }

    /// Host equivalent of JS `Atomics.wait` on an `Int32Array` element at
    /// byte `offset` (must be 4-aligned and inside `byte_length`).
    /// Blocks the calling thread in the same futex registry as JS
    /// `Atomics.wait`/`notify`, so JS `Atomics.notify` wakes it and vice
    /// versa. `timeout: None` waits indefinitely.
    ///
    /// # Errors
    ///
    /// Returns `Err` for misaligned/out-of-bounds `offset` or if the futex
    /// registry lock is poisoned.
    pub fn wait_i32(
        &self,
        offset: usize,
        expected: i32,
        timeout: Option<Duration>,
    ) -> Result<SharedWaitResult, String> {
        self.wait_host(offset, expected, timeout)
    }

    /// Host equivalent of JS `Atomics.wait` on a `BigInt64Array` element at
    /// byte `offset` (must be 8-aligned and inside `byte_length`).
    /// See [`wait_i32`](Self::wait_i32).
    ///
    /// # Errors
    ///
    /// Returns `Err` for misaligned/out-of-bounds `offset` or if the futex
    /// registry lock is poisoned.
    pub fn wait_i64(
        &self,
        offset: usize,
        expected: i64,
        timeout: Option<Duration>,
    ) -> Result<SharedWaitResult, String> {
        self.wait_host(offset, expected, timeout)
    }

    // sys::time::Duration == std no nativo; difere no wasm-js.
    #[allow(unused_qualifications)]
    fn wait_host<E: crate::builtins::typed_array::Element + PartialEq>(
        &self,
        offset: usize,
        expected: E,
        timeout: Option<Duration>,
    ) -> Result<SharedWaitResult, String> {
        let size = size_of::<E>();
        let len = self.byte_length();
        if !offset.is_multiple_of(size) {
            return Err(format!("wait offset {offset} is not {size}-byte aligned"));
        }
        if offset.checked_add(size).is_none_or(|end| end > len) {
            return Err(format!(
                "wait offset {offset} out of bounds for byteLength {len}"
            ));
        }
        let timeout = timeout.map(|d| {
            crate::sys::time::Duration::from_nanos(u64::try_from(d.as_nanos()).unwrap_or(u64::MAX))
        });
        // SAFETY: alignment and bounds checked above; the backing store is
        // u64-aligned (owned allocation asserts it, `from_external`
        // requires it).
        let result =
            unsafe { crate::builtins::atomics::futex::wait(self, len, offset, expected, timeout) }
                .map_err(|e| format!("{e:?}"))?;
        Ok(match result {
            crate::builtins::atomics::futex::AtomicsWaitResult::Ok => SharedWaitResult::Ok,
            crate::builtins::atomics::futex::AtomicsWaitResult::NotEqual => {
                SharedWaitResult::NotEqual
            }
            crate::builtins::atomics::futex::AtomicsWaitResult::TimedOut => {
                SharedWaitResult::TimedOut
            }
        })
    }

    /// Host equivalent of JS `Atomics.notify`: wakes at most `count`
    /// waiters (JS `Atomics.wait` or host `wait_i32`/`wait_i64`) registered
    /// at byte `offset`, returning how many were woken. Returns `0` when
    /// `offset` is outside the current `byte_length`.
    pub fn notify(&self, offset: usize, count: u64) -> u64 {
        if offset >= self.byte_length() {
            return 0;
        }
        crate::builtins::atomics::futex::notify(self, offset, count).unwrap_or(0)
    }

    /// Wakes and removes every futex waiter registered by `thread_id`
    /// (JS `Atomics.wait` or host wait, on any buffer), returning how many
    /// were woken. Woken waiters return [`SharedWaitResult::Ok`] / JS
    /// `"ok"`. Intended for Worker termination so a thread blocked in an
    /// infinite wait can observe the shutdown flag.
    pub fn wake_thread_waits(thread_id: std::thread::ThreadId) -> u64 {
        crate::builtins::atomics::futex::wake_thread_waits(thread_id).unwrap_or(0)
    }
}

impl IntrinsicObject for SharedArrayBuffer {
    fn init(realm: &Realm) {
        let _timer = Profiler::global().start_event(std::any::type_name::<Self>(), "init");

        let flag_attributes = Attribute::CONFIGURABLE | Attribute::NON_ENUMERABLE;

        let get_species = BuiltInBuilder::callable(realm, Self::get_species)
            .name(js_string!("get [Symbol.species]"))
            .build();

        let get_byte_length = BuiltInBuilder::callable(realm, Self::get_byte_length)
            .name(js_string!("get byteLength"))
            .build();

        let get_growable = BuiltInBuilder::callable(realm, Self::get_growable)
            .name(js_string!("get growable"))
            .build();

        let get_max_byte_length = BuiltInBuilder::callable(realm, Self::get_max_byte_length)
            .name(js_string!("get maxByteLength"))
            .build();

        BuiltInBuilder::from_standard_constructor::<Self>(realm)
            .static_accessor(
                JsSymbol::species(),
                Some(get_species),
                None,
                Attribute::CONFIGURABLE,
            )
            .accessor(
                js_string!("byteLength"),
                Some(get_byte_length),
                None,
                flag_attributes,
            )
            .accessor(
                js_string!("growable"),
                Some(get_growable),
                None,
                flag_attributes,
            )
            .accessor(
                js_string!("maxByteLength"),
                Some(get_max_byte_length),
                None,
                flag_attributes,
            )
            .method(Self::slice, js_string!("slice"), 2)
            .method(Self::grow, js_string!("grow"), 1)
            .property(
                JsSymbol::to_string_tag(),
                Self::NAME,
                Attribute::READONLY | Attribute::NON_ENUMERABLE | Attribute::CONFIGURABLE,
            )
            .build();
    }

    fn get(intrinsics: &Intrinsics) -> JsObject {
        Self::STANDARD_CONSTRUCTOR(intrinsics.constructors()).constructor()
    }
}

impl BuiltInObject for SharedArrayBuffer {
    const NAME: JsString = StaticJsStrings::SHARED_ARRAY_BUFFER;
}

impl BuiltInConstructor for SharedArrayBuffer {
    const LENGTH: usize = 1;
    const P: usize = 6;
    const SP: usize = 1;

    const STANDARD_CONSTRUCTOR: fn(&StandardConstructors) -> &StandardConstructor =
        StandardConstructors::shared_array_buffer;

    /// `25.1.3.1 SharedArrayBuffer ( length [ , options ] )`
    ///
    /// More information:
    ///  - [ECMAScript reference][spec]
    ///
    /// [spec]: https://tc39.es/ecma262/#sec-sharedarraybuffer-constructor
    fn constructor(
        new_target: &JsValue,
        args: &[JsValue],
        context: &mut Context,
    ) -> JsResult<JsValue> {
        // 1. If NewTarget is undefined, throw a TypeError exception.
        if new_target.is_undefined() {
            return Err(JsNativeError::typ()
                .with_message("ArrayBuffer.constructor called with undefined new target")
                .into());
        }

        // 2. Let byteLength be ? ToIndex(length).
        let byte_len = args.get_or_undefined(0).to_index(context)?;

        // 3. Let requestedMaxByteLength be ? GetArrayBufferMaxByteLengthOption(options).
        let max_byte_len = get_max_byte_len(args.get_or_undefined(1), context)?;

        // 4. Return ? AllocateSharedArrayBuffer(NewTarget, byteLength, requestedMaxByteLength).
        Ok(Self::allocate(new_target, byte_len, max_byte_len, context)?
            .upcast()
            .into())
    }
}

impl SharedArrayBuffer {
    /// `get SharedArrayBuffer [ @@species ]`
    ///
    /// More information:
    ///  - [ECMAScript reference][spec]
    ///
    /// [spec]: https://tc39.es/ecma262/#sec-sharedarraybuffer-@@species
    #[allow(clippy::unnecessary_wraps)]
    fn get_species(this: &JsValue, _: &[JsValue], _: &mut Context) -> JsResult<JsValue> {
        // 1. Return the this value.
        Ok(this.clone())
    }

    /// `get SharedArrayBuffer.prototype.byteLength`
    ///
    /// More information:
    ///  - [ECMAScript reference][spec]
    ///
    /// [spec]: https://tc39.es/ecma262/#sec-get-sharedarraybuffer.prototype.bytelength
    pub(crate) fn get_byte_length(
        this: &JsValue,
        _args: &[JsValue],
        _: &mut Context,
    ) -> JsResult<JsValue> {
        // 1. Let O be the this value.
        // 2. Perform ? RequireInternalSlot(O, [[ArrayBufferData]]).
        // 3. If IsSharedArrayBuffer(O) is true, throw a TypeError exception.
        let buf = this
            .as_object()
            .and_then(JsObject::downcast_ref::<Self>)
            .ok_or_else(|| {
                JsNativeError::typ()
                    .with_message("SharedArrayBuffer.byteLength called with invalid value")
            })?;

        // 4. Let length be ArrayBufferByteLength(O, seq-cst).
        let len = buf.bytes(Ordering::SeqCst).len() as u64;

        // 5. Return 𝔽(length).
        Ok(len.into())
    }

    /// [`get SharedArrayBuffer.prototype.growable`][spec].
    ///
    /// [spec]: https://tc39.es/ecma262/#sec-get-sharedarraybuffer.prototype.growable
    pub(crate) fn get_growable(
        this: &JsValue,
        _args: &[JsValue],
        _context: &mut Context,
    ) -> JsResult<JsValue> {
        // 1. Let O be the this value.
        // 2. Perform ? RequireInternalSlot(O, [[ArrayBufferData]]).
        // 3. If IsSharedArrayBuffer(O) is false, throw a TypeError exception.
        let buf = this
            .as_object()
            .and_then(JsObject::downcast_ref::<Self>)
            .ok_or_else(|| {
                JsNativeError::typ()
                    .with_message("get SharedArrayBuffer.growable called with invalid `this`")
            })?;

        // 4. If IsFixedLengthArrayBuffer(O) is false, return true; otherwise return false.
        Ok(JsValue::from(!buf.is_fixed_len()))
    }

    /// [`get SharedArrayBuffer.prototype.maxByteLength`][spec].
    ///
    /// [spec]: https://tc39.es/ecma262/#sec-get-sharedarraybuffer.prototype.maxbytelength
    pub(crate) fn get_max_byte_length(
        this: &JsValue,
        _args: &[JsValue],
        _context: &mut Context,
    ) -> JsResult<JsValue> {
        // 1. Let O be the this value.
        // 2. Perform ? RequireInternalSlot(O, [[ArrayBufferData]]).
        // 3. If IsSharedArrayBuffer(O) is false, throw a TypeError exception.
        let buf = this
            .as_object()
            .and_then(JsObject::downcast_ref::<Self>)
            .ok_or_else(|| {
                JsNativeError::typ()
                    .with_message("get SharedArrayBuffer.maxByteLength called with invalid value")
            })?;

        // 4. If IsFixedLengthArrayBuffer(O) is true, then
        //     a. Let length be O.[[ArrayBufferByteLength]].
        // 5. Else,
        //     a. Let length be O.[[ArrayBufferMaxByteLength]].
        // 6. Return 𝔽(length).
        Ok(buf.data.buffer.len().into())
    }

    /// [`SharedArrayBuffer.prototype.grow ( newLength )`][spec].
    ///
    /// [spec]: https://tc39.es/ecma262/sec-sharedarraybuffer.prototype.grow
    pub(crate) fn grow(
        this: &JsValue,
        args: &[JsValue],
        context: &mut Context,
    ) -> JsResult<JsValue> {
        // 1. Let O be the this value.
        // 3. If IsSharedArrayBuffer(O) is false, throw a TypeError exception.
        let Some(buf) = this
            .as_object()
            .and_then(|o| o.clone().downcast::<Self>().ok())
        else {
            return Err(JsNativeError::typ()
                .with_message("SharedArrayBuffer.grow called with non-object value")
                .into());
        };

        // 2. Perform ? RequireInternalSlot(O, [[ArrayBufferMaxByteLength]]).
        if buf.borrow().data.is_fixed_len() {
            return Err(JsNativeError::typ()
                .with_message("SharedArrayBuffer.grow: cannot grow a fixed-length buffer")
                .into());
        }

        // 4. Let newByteLength be ? ToIndex(newLength).
        let new_byte_len = args.get_or_undefined(0).to_index(context)?;

        // TODO: 5. Let hostHandled be ? HostGrowSharedArrayBuffer(O, newByteLength).
        // 6. If hostHandled is handled, return undefined.
        // Used in engines to handle WASM buffers in a special way, but we don't
        // have a WASM interpreter in place yet.

        // 7. Let isLittleEndian be the value of the [[LittleEndian]] field of the surrounding agent's Agent Record.
        // 8. Let byteLengthBlock be O.[[ArrayBufferByteLengthData]].
        // 9. Let currentByteLengthRawBytes be GetRawBytesFromSharedBlock(byteLengthBlock, 0, biguint64, true, seq-cst).
        // 10. Let newByteLengthRawBytes be NumericToRawBytes(biguint64, ℤ(newByteLength), isLittleEndian).

        let buf = buf.borrow();
        let buf = &buf.data;

        // d. If newByteLength < currentByteLength or newByteLength > O.[[ArrayBufferMaxByteLength]], throw a RangeError exception.
        if new_byte_len > buf.data.buffer.len() as u64 {
            return Err(JsNativeError::range()
                .with_message(
                    "SharedArrayBuffer.grow: new length cannot be bigger than `maxByteLength`",
                )
                .into());
        }

        // 11. Repeat, (compare-and-exchange loop; see `Inner::grow_to`)
        // telegram-rust patch: `grow_to` also runs the host `on_grow` commit
        // hook before publishing the new length (HostGrowSharedArrayBuffer).
        if !buf.data.grow_to(new_byte_len as usize) {
            return Err(JsNativeError::range()
                .with_message("SharedArrayBuffer.grow: failed to grow buffer to new length")
                .into());
        }

        Ok(JsValue::undefined())
    }

    /// `SharedArrayBuffer.prototype.slice ( start, end )`
    ///
    /// More information:
    ///  - [ECMAScript reference][spec]
    ///
    /// [spec]: https://tc39.es/ecma262/#sec-sharedarraybuffer.prototype.slice
    fn slice(this: &JsValue, args: &[JsValue], context: &mut Context) -> JsResult<JsValue> {
        // 1. Let O be the this value.
        // 2. Perform ? RequireInternalSlot(O, [[ArrayBufferData]]).
        // 3. If IsSharedArrayBuffer(O) is false, throw a TypeError exception.
        let buf = this
            .as_object()
            .and_then(|o| o.clone().downcast::<Self>().ok())
            .ok_or_else(|| {
                JsNativeError::typ()
                    .with_message("SharedArrayBuffer.slice called with invalid `this` value")
            })?;

        // 4. Let len be ArrayBufferByteLength(O, seq-cst).
        let len = buf.borrow().data.len(Ordering::SeqCst);

        // 5. Let relativeStart be ? ToIntegerOrInfinity(start).
        // 6. If relativeStart = -∞, let first be 0.
        // 7. Else if relativeStart < 0, let first be max(len + relativeStart, 0).
        // 8. Else, let first be min(relativeStart, len).
        let first = Array::get_relative_start(context, args.get_or_undefined(0), len as u64)?;

        // 9. If end is undefined, let relativeEnd be len; else let relativeEnd be ? ToIntegerOrInfinity(end).
        // 10. If relativeEnd = -∞, let final be 0.
        // 11. Else if relativeEnd < 0, let final be max(len + relativeEnd, 0).
        // 12. Else, let final be min(relativeEnd, len).
        let final_ = Array::get_relative_end(context, args.get_or_undefined(1), len as u64)?;

        // 13. Let newLen be max(final - first, 0).
        let new_len = final_.saturating_sub(first);

        // 14. Let ctor be ? SpeciesConstructor(O, %SharedArrayBuffer%).
        let ctor = buf
            .clone()
            .upcast()
            .species_constructor(StandardConstructors::shared_array_buffer, context)?;

        // 15. Let new be ? Construct(ctor, « 𝔽(newLen) »).
        let new = ctor.construct(&[new_len.into()], Some(&ctor), context)?;

        {
            let buf = buf.borrow();
            let buf = &buf.data;
            // 16. Perform ? RequireInternalSlot(new, [[ArrayBufferData]]).
            // 17. If IsSharedArrayBuffer(new) is false, throw a TypeError exception.
            let new = new.downcast_ref::<Self>().ok_or_else(|| {
                JsNativeError::typ()
                    .with_message("SharedArrayBuffer constructor returned invalid object")
            })?;

            // 18. If new.[[ArrayBufferData]] is O.[[ArrayBufferData]], throw a TypeError exception.
            if std::ptr::eq(buf.as_ptr(), new.as_ptr()) {
                return Err(JsNativeError::typ()
                    .with_message("cannot reuse the same SharedArrayBuffer for a slice operation")
                    .into());
            }

            // 19. If ArrayBufferByteLength(new, seq-cst) < newLen, throw a TypeError exception.
            if (new.len(Ordering::SeqCst) as u64) < new_len {
                return Err(JsNativeError::typ()
                    .with_message("invalid size of constructed SharedArrayBuffer")
                    .into());
            }

            let first = first as usize;
            let new_len = new_len as usize;

            // 20. Let fromBuf be O.[[ArrayBufferData]].
            let from_buf = &buf.bytes_with_len(len)[first..];

            // 21. Let toBuf be new.[[ArrayBufferData]].
            let to_buf = new;

            // Sanity check to ensure there is enough space inside `from_buf` for
            // `new_len` elements.
            debug_assert!(from_buf.len() >= new_len);

            // 22. Perform CopyDataBlockBytes(toBuf, 0, fromBuf, first, newLen).
            // SAFETY: `get_slice_range` will always return indices that are in-bounds.
            // This also means that the newly created buffer will have at least `new_len` elements
            // to write to.
            unsafe { copy_shared_to_shared(from_buf.as_ptr(), to_buf.as_ptr().cast(), new_len) }
        }

        // 23. Return new.
        Ok(new.into())
    }

    /// `AllocateSharedArrayBuffer ( constructor, byteLength [ , maxByteLength ] )`
    ///
    /// More information:
    ///  - [ECMAScript reference][spec]
    ///
    /// [spec]: https://tc39.es/ecma262/#sec-allocatesharedarraybuffer
    pub(crate) fn allocate(
        constructor: &JsValue,
        byte_len: u64,
        max_byte_len: Option<u64>,
        context: &mut Context,
    ) -> JsResult<JsObject<SharedArrayBuffer>> {
        // 1. Let slots be « [[ArrayBufferData]] ».
        // 2. If maxByteLength is present and maxByteLength is not empty, let allocatingGrowableBuffer
        //    be true; otherwise let allocatingGrowableBuffer be false.
        // 3. If allocatingGrowableBuffer is true, then
        //     a. If byteLength > maxByteLength, throw a RangeError exception.
        //     b. Append [[ArrayBufferByteLengthData]] and [[ArrayBufferMaxByteLength]] to slots.
        // 4. Else,
        //     a. Append [[ArrayBufferByteLength]] to slots.
        if let Some(max_byte_len) = max_byte_len {
            if byte_len > max_byte_len {
                return Err(JsNativeError::range()
                    .with_message("`length` cannot be bigger than `maxByteLength`")
                    .into());
            }
        }

        // 5. Let obj be ? OrdinaryCreateFromConstructor(constructor, "%SharedArrayBuffer.prototype%", slots).
        let prototype = get_prototype_from_constructor(
            constructor,
            StandardConstructors::shared_array_buffer,
            context,
        )?;

        // 6. If allocatingGrowableBuffer is true, let allocLength be maxByteLength;
        //    otherwise let allocLength be byteLength.
        let alloc_len = max_byte_len.unwrap_or(byte_len);

        // 7. Let block be ? CreateSharedByteDataBlock(allocLength).
        // 8. Set obj.[[ArrayBufferData]] to block.
        let block = create_shared_byte_data_block(alloc_len, context)?;

        // 9. If allocatingGrowableBuffer is true, then
        // `byte_len` must fit inside an `usize` thanks to the checks inside
        // `create_shared_byte_data_block`.
        // a. Assert: byteLength ≤ maxByteLength.
        // b. Let byteLengthBlock be ? CreateSharedByteDataBlock(8).
        // c. Perform SetValueInBuffer(byteLengthBlock, 0, biguint64, ℤ(byteLength), true, seq-cst).
        // d. Set obj.[[ArrayBufferByteLengthData]] to byteLengthBlock.
        // e. Set obj.[[ArrayBufferMaxByteLength]] to maxByteLength.
        let current_len = max_byte_len.map(|_| Arc::new(AtomicUsize::new(byte_len as usize)));

        // 10. Else,
        //     a. Set obj.[[ArrayBufferByteLength]] to byteLength.
        let obj = JsObject::new(
            context.root_shape(),
            prototype,
            Self {
                data: Arc::new(Inner {
                    buffer: SharedBytes::Owned(block),
                    current_len,
                    on_grow: None,
                }),
            },
        );

        // 11. Return obj.
        Ok(obj)
    }
}

/// [`CreateSharedByteDataBlock ( size )`][spec] abstract operation.
///
/// Creates a new `Arc<Vec<AtomicU8>>` that can be used as a backing buffer for a [`SharedArrayBuffer`].
///
/// For more information, check the [spec][spec].
///
/// [spec]: https://tc39.es/ecma262/#sec-createsharedbytedatablock
pub(crate) fn create_shared_byte_data_block(
    size: u64,
    context: &mut Context,
) -> JsResult<Box<[AtomicU8]>> {
    if size > context.host_hooks().max_buffer_size(context) {
        return Err(JsNativeError::range()
            .with_message(
                "cannot allocate a buffer that exceeds the maximum buffer size".to_string(),
            )
            .into());
    }

    // 1. Let db be a new Shared Data Block value consisting of size bytes. If it is impossible to
    //    create such a Shared Data Block, throw a RangeError exception.
    let size = size.try_into().map_err(|e| {
        JsNativeError::range().with_message(format!("couldn't allocate the data block: {e}"))
    })?;

    if size == 0 {
        // Must ensure we don't allocate a zero-sized buffer.
        return Ok(Box::default());
    }

    // 2. Let execution be the [[CandidateExecution]] field of the surrounding agent's Agent Record.
    // 3. Let eventsRecord be the Agent Events Record of execution.[[EventsRecords]] whose
    //    [[AgentSignifier]] is AgentSignifier().
    // 4. Let zero be « 0 ».
    // 5. For each index i of db, do
    //     a. Append WriteSharedMemory { [[Order]]: init, [[NoTear]]: true, [[Block]]: db,
    //        [[ByteIndex]]: i, [[ElementSize]]: 1, [[Payload]]: zero } to eventsRecord.[[EventList]].
    // 6. Return db.

    // Initializing a boxed slice of atomics is almost impossible using safe code.
    // This replaces that with a simple `alloc` and some casts to convert the allocation
    // to `Box<[AtomicU8]>`.

    let layout = alloc::Layout::array::<AtomicU8>(size).map_err(|e| {
        JsNativeError::range().with_message(format!("couldn't allocate the data block: {e}"))
    })?;

    // SAFETY: We already returned if `size == 0`, making this safe.
    let ptr: *mut AtomicU8 = unsafe { alloc::alloc_zeroed(layout).cast() };

    if ptr.is_null() {
        return Err(JsNativeError::range()
            .with_message("memory allocator failed to allocate buffer")
            .into());
    }

    // SAFETY:
    // - It is ensured by the layout that `buffer` has `size` contiguous elements
    // on its allocation.
    // - The original `ptr` doesn't escape outside this function.
    // - `buffer` is a valid pointer by the null check above.
    let buffer = unsafe { Box::from_raw(std::slice::from_raw_parts_mut(ptr, size)) };

    // Just for good measure, since our implementation depends on having a pointer aligned
    // to the alignment of `u64`.
    // This could be replaced with a custom `Box` implementation, but most architectures
    // already align pointers to 8 bytes, so it's a lot of work for such a small
    // compatibility improvement.
    assert_eq!(buffer.as_ptr().addr() % align_of::<u64>(), 0);

    // 3. Return db.
    Ok(buffer)
}
