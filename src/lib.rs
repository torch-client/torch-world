mod config;
mod logger;
mod pipe;
mod world;

use std::panic::{self, AssertUnwindSafe};
use std::ptr;
use std::slice;
use std::time::Duration;

use config::WorldOptions;
use world::World;

pub const TW_ABI_VERSION: u32 = 3;

pub struct TwWorld(World);

#[repr(C)]
pub struct TwStatus {
    pub state: u32,
    pub chunks_done: u32,
    pub chunks_total: u32,
}

fn guard<R>(fallback: R, f: impl FnOnce() -> R) -> R {
    panic::catch_unwind(AssertUnwindSafe(f)).unwrap_or(fallback)
}

unsafe fn world<'a>(w: *mut TwWorld) -> Option<&'a World> {
    unsafe { w.as_ref() }.map(|handle| &handle.0)
}

#[unsafe(no_mangle)]
pub extern "C" fn tw_abi_version() -> u32 {
    TW_ABI_VERSION
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn tw_start(config_json: *const u8, len: usize) -> *mut TwWorld {
    guard(ptr::null_mut(), || {
        let bytes: &[u8] = if len == 0 || config_json.is_null() {
            &[]
        } else {
            unsafe { slice::from_raw_parts(config_json, len) }
        };
        match WorldOptions::parse(bytes) {
            Ok(options) => Box::into_raw(Box::new(TwWorld(World::start(options)))),
            Err(_) => ptr::null_mut(),
        }
    })
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn tw_poll(w: *mut TwWorld, out: *mut TwStatus) -> i32 {
    guard(-1, || {
        let Some(world) = (unsafe { world(w) }) else {
            return -1;
        };
        if out.is_null() {
            return -1;
        }
        let status = world.status();

        unsafe {
            out.write(TwStatus {
                state: status.state,
                chunks_done: status.chunks_done,
                chunks_total: status.chunks_total,
            });
        }
        0
    })
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn tw_write(w: *mut TwWorld, buf: *const u8, len: usize) -> isize {
    guard(-1, || {
        let Some(world) = (unsafe { world(w) }) else {
            return -1;
        };
        let data: &[u8] = if len == 0 || buf.is_null() {
            &[]
        } else {
            unsafe { slice::from_raw_parts(buf, len) }
        };
        if world.pipe().write_from_client(data) {
            isize::try_from(data.len()).unwrap_or(isize::MAX)
        } else {
            -1
        }
    })
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn tw_read(
    w: *mut TwWorld,
    buf: *mut u8,
    cap: usize,
    timeout_ms: u32,
) -> isize {
    guard(-1, || {
        let Some(world) = (unsafe { world(w) }) else {
            return -1;
        };
        let out: &mut [u8] = if cap == 0 || buf.is_null() {
            &mut []
        } else {
            unsafe { slice::from_raw_parts_mut(buf, cap) }
        };
        match world
            .pipe()
            .read_to_client(out, Duration::from_millis(u64::from(timeout_ms)))
        {
            Some(count) => isize::try_from(count).unwrap_or(isize::MAX),
            None => -1,
        }
    })
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn tw_set_paused(w: *mut TwWorld, paused: bool) {
    guard((), || {
        if let Some(world) = unsafe { world(w) } {
            world.set_paused(paused);
        }
    });
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn tw_save(w: *mut TwWorld) {
    guard((), || {
        if let Some(world) = unsafe { world(w) } {
            world.save();
        }
    });
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn tw_stop(w: *mut TwWorld) {
    guard((), || {
        if let Some(world) = unsafe { world(w) } {
            world.stop();
        }
    });
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn tw_error(w: *mut TwWorld, buf: *mut u8, cap: usize) -> usize {
    guard(0, || {
        let Some(world) = (unsafe { world(w) }) else {
            return 0;
        };
        let Some(error) = world.error() else {
            return 0;
        };
        let bytes = error.as_bytes();
        if !buf.is_null() {
            let count = bytes.len().min(cap);

            unsafe { ptr::copy_nonoverlapping(bytes.as_ptr(), buf, count) };
        }
        bytes.len()
    })
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn tw_free(w: *mut TwWorld) {
    if w.is_null() {
        return;
    }

    let handle = unsafe { Box::from_raw(w) };
    guard((), move || {
        handle.0.join();
        drop(handle);
    });
}
