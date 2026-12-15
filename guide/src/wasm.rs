//! The WebAssembly entry points, for the VS Code and Cursor extension.
//! Text crosses as UTF-8 JSON in the module's memory:
//!
//! ```text
//! ptr = guide_alloc(len)            write the request or event there
//! job = guide_new(ptr, len)         a Request; 0 when it is not one
//! out = guide_step(job, ptr, len)   an Event in, a Step out
//!       out is (ptr << 32) | len;   read it, then guide_free(ptr, len)
//! guide_drop(job)
//! guide_refresh_quiet_secs()        how long a changed diff must hold still
//! guide_refresh_latest_secs()       before the guide is asked for again
//! ```
//!
//! The module imports nothing, so the host needs no glue code.

use crate::{Event, Job, Next, Request, Step};
use std::{cell::RefCell, collections::BTreeMap};

thread_local! {
    static JOBS: RefCell<(u32, BTreeMap<u32, Job>)> = const { RefCell::new((0, BTreeMap::new())) };
}

/// Hands `bytes` to the host, which gives them back with [`guide_free`].
fn hand_out(bytes: Vec<u8>) -> (*mut u8, usize) {
    // A boxed slice has no spare capacity, so its length alone frees it.
    let bytes = bytes.into_boxed_slice();
    let len = bytes.len();
    (Box::into_raw(bytes).cast(), len)
}

/// Room for `len` bytes, for the host to write into.
#[unsafe(no_mangle)]
pub extern "C" fn guide_alloc(len: usize) -> *mut u8 {
    hand_out(vec![0; len]).0
}

/// Gives back what [`guide_alloc`] or [`guide_step`] handed out.
///
/// # Safety
/// `ptr` and `len` must be those of one such hand-out, freed once.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn guide_free(ptr: *mut u8, len: usize) {
    drop(unsafe { Box::from_raw(std::ptr::slice_from_raw_parts_mut(ptr, len)) });
}

/// # Safety
/// `ptr` must be `len` bytes the host wrote into a [`guide_alloc`] hand-out.
unsafe fn text<'a>(ptr: *const u8, len: usize) -> &'a str {
    std::str::from_utf8(unsafe { std::slice::from_raw_parts(ptr, len) }).unwrap_or_default()
}

/// Starts a job from a [`Request`] as JSON. Returns its number, or 0 when
/// the JSON is not a request.
///
/// # Safety
/// As for [`text`].
#[unsafe(no_mangle)]
pub unsafe extern "C" fn guide_new(ptr: *const u8, len: usize) -> u32 {
    let Ok(request) = serde_json::from_str::<Request>(unsafe { text(ptr, len) }) else {
        return 0;
    };
    JOBS.with_borrow_mut(|(last, jobs)| {
        *last += 1;
        jobs.insert(*last, Job::new(request));
        *last
    })
}

/// Takes an [`Event`] as JSON and returns the [`Step`] as JSON, packed as
/// `(ptr << 32) | len`. The host frees it with [`guide_free`].
///
/// # Safety
/// As for [`text`].
#[unsafe(no_mangle)]
pub unsafe extern "C" fn guide_step(job: u32, ptr: *const u8, len: usize) -> u64 {
    let fail = |message: &str| Step {
        show: Vec::new(),
        next: Next::Fail {
            message: message.to_string(),
        },
    };
    let step = match serde_json::from_str::<Event>(unsafe { text(ptr, len) }) {
        Ok(event) => JOBS.with_borrow_mut(|(_, jobs)| match jobs.get_mut(&job) {
            Some(job) => job.step(event),
            None => fail("the guide is no longer being made"),
        }),
        Err(error) => fail(&format!(
            "the editor reported what is not an event: {error}"
        )),
    };
    let (ptr, len) = hand_out(serde_json::to_vec(&step).unwrap_or_default());
    ((ptr as u64) << 32) | len as u64
}

/// Forgets a job.
#[unsafe(no_mangle)]
pub extern "C" fn guide_drop(job: u32) {
    JOBS.with_borrow_mut(|(_, jobs)| jobs.remove(&job));
}

/// [`crate::REFRESH_QUIET_SECS`].
#[unsafe(no_mangle)]
pub extern "C" fn guide_refresh_quiet_secs() -> u32 {
    crate::REFRESH_QUIET_SECS as u32
}

/// [`crate::REFRESH_LATEST_SECS`].
#[unsafe(no_mangle)]
pub extern "C" fn guide_refresh_latest_secs() -> u32 {
    crate::REFRESH_LATEST_SECS as u32
}
