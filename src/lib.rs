mod config;
#[cfg_attr(target_family = "wasm", path = "lan_wasm.rs")]
mod lan;
mod locator;
mod logger;
mod pipe;
#[cfg(not(any(target_family = "wasm", target_os = "android")))]
mod session_check;
mod surface;
mod world;

use std::panic::{self, AssertUnwindSafe};
use std::ptr;
use std::slice;
use std::time::Duration;

use config::WorldOptions;
use locator::{Locator, LocatorOptions};
use surface::{Poll, Surface, SurfaceOptions, TwSurfacePoint, TwSurfaceTile};
use world::World;

pub const TW_ABI_VERSION: u32 = 6;

pub const TW_LAN_INVALID: i32 = -1;
pub const TW_LAN_PORT_UNAVAILABLE: i32 = -2;

pub struct TwWorld(World);

#[repr(C)]
pub struct TwStatus {
    pub state: u32,
    pub chunks_done: u32,
    pub chunks_total: u32,
}

#[repr(C)]
pub struct TwLanStatus {
    pub port: i32,
    pub guest_commands: u8,
    pub force_game_mode: u8,
}

fn guard<R>(fallback: R, f: impl FnOnce() -> R) -> R {
    panic::catch_unwind(AssertUnwindSafe(f)).unwrap_or(fallback)
}

pub struct TwLocator(Locator);

#[repr(C)]
pub struct TwLocateResult {
    pub x: i32,
    pub y: i32,
    pub z: i32,
    pub chunks_checked: u32,
}

unsafe fn bytes<'a>(ptr: *const u8, len: usize) -> &'a [u8] {
    if len == 0 || ptr.is_null() {
        &[]
    } else {
        unsafe { slice::from_raw_parts(ptr, len) }
    }
}

unsafe fn locator<'a>(l: *mut TwLocator) -> Option<&'a Locator> {
    unsafe { l.as_ref() }.map(|handle| &handle.0)
}

unsafe fn world<'a>(w: *mut TwWorld) -> Option<&'a World> {
    unsafe { w.as_ref() }.map(|handle| &handle.0)
}

#[unsafe(no_mangle)]
pub extern "C" fn tw_abi_version() -> u32 {
    TW_ABI_VERSION
}

#[cfg(target_family = "wasm")]
#[unsafe(no_mangle)]
pub extern "C" fn tw_alloc(len: usize) -> *mut u8 {
    let mut buf = Vec::<u8>::with_capacity(len.max(1));
    let ptr = buf.as_mut_ptr();
    std::mem::forget(buf);
    ptr
}

#[cfg(target_family = "wasm")]
#[unsafe(no_mangle)]
pub unsafe extern "C" fn tw_dealloc(ptr: *mut u8, len: usize) {
    if !ptr.is_null() {
        drop(unsafe { Vec::from_raw_parts(ptr, 0, len.max(1)) });
    }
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
pub unsafe extern "C" fn tw_lan_open(w: *mut TwWorld, port: u16) -> i32 {
    guard(TW_LAN_INVALID, || {
        let Some(world) = (unsafe { world(w) }) else {
            return TW_LAN_INVALID;
        };
        world.lan().open_port(port)
    })
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn tw_lan_close(w: *mut TwWorld) {
    guard((), || {
        if let Some(world) = unsafe { world(w) } {
            world.lan().close();
        }
    });
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn tw_lan_set(w: *mut TwWorld, guest_commands: bool, force_game_mode: bool) {
    guard((), || {
        if let Some(world) = unsafe { world(w) } {
            world.lan().set(guest_commands, force_game_mode);
        }
    });
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn tw_lan_status(w: *mut TwWorld, out: *mut TwLanStatus) -> i32 {
    guard(-1, || {
        let Some(world) = (unsafe { world(w) }) else {
            return -1;
        };
        if out.is_null() {
            return -1;
        }
        let status = world.lan().status();
        unsafe { out.write(status) };
        0
    })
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

#[unsafe(no_mangle)]
pub unsafe extern "C" fn tw_locator_new(options_json: *const u8, len: usize) -> *mut TwLocator {
    guard(ptr::null_mut(), || {
        let options = match LocatorOptions::parse(unsafe { bytes(options_json, len) }) {
            Ok(options) => options,
            Err(error) => {
                log::error!("tw_locator_new: {error}");
                return ptr::null_mut();
            }
        };
        match Locator::new(options) {
            Ok(locator) => Box::into_raw(Box::new(TwLocator(locator))),
            Err(error) => {
                log::error!("tw_locator_new: {error}");
                ptr::null_mut()
            }
        }
    })
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn tw_locate_start(
    l: *mut TwLocator,
    query: *const u8,
    len: usize,
    dimension: u32,
    x: i32,
    y: i32,
    z: i32,
) -> i32 {
    guard(-1, || {
        let Some(locator) = (unsafe { locator(l) }) else {
            return -1;
        };
        let Ok(query) = std::str::from_utf8(unsafe { bytes(query, len) }) else {
            return -1;
        };
        if locator.start(query, dimension, [x, y, z]) { 0 } else { -1 }
    })
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn tw_locate_poll(l: *mut TwLocator, out: *mut TwLocateResult) -> i32 {
    guard(-1, || {
        let Some(locator) = (unsafe { locator(l) }) else {
            return -1;
        };
        let (state, found) = locator.poll();
        if !out.is_null() {
            unsafe {
                out.write(TwLocateResult {
                    x: found.x,
                    y: found.y,
                    z: found.z,
                    chunks_checked: found.chunks_checked,
                });
            }
        }
        state
    })
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn tw_locate_cancel(l: *mut TwLocator) {
    guard((), || {
        if let Some(locator) = unsafe { locator(l) } {
            locator.cancel();
        }
    });
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn tw_locator_error(l: *mut TwLocator, buf: *mut u8, cap: usize) -> usize {
    guard(0, || {
        let Some(message) = (unsafe { locator(l) }).and_then(Locator::error) else {
            return 0;
        };
        let bytes = message.as_bytes();
        if !buf.is_null() && cap > 0 {
            let n = bytes.len().min(cap);
            unsafe { ptr::copy_nonoverlapping(bytes.as_ptr(), buf, n) };
        }
        bytes.len()
    })
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn tw_locator_free(l: *mut TwLocator) {
    if l.is_null() {
        return;
    }
    let handle = unsafe { Box::from_raw(l) };
    guard((), move || {
        handle.0.join();
        drop(handle);
    });
}

pub struct TwSurface(Surface);

#[unsafe(no_mangle)]
pub unsafe extern "C" fn tw_surface_new(options_json: *const u8, len: usize) -> *mut TwSurface {
    guard(ptr::null_mut(), || {
        let surface = SurfaceOptions::parse(unsafe { bytes(options_json, len) })
            .and_then(|options| Surface::new(&options));
        match surface {
            Ok(surface) => Box::into_raw(Box::new(TwSurface(surface))),
            Err(error) => {
                log::error!("tw_surface_new: {error}");
                ptr::null_mut()
            }
        }
    })
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn tw_surface_request(
    s: *const TwSurface,
    x: i32,
    z: i32,
    step: u32,
    size: u32,
) -> i32 {
    guard(-1, || {
        let Some(surface) = (unsafe { s.as_ref() }) else {
            return -1;
        };
        if surface.0.request(TwSurfaceTile { x, z, step, size }) { 0 } else { -1 }
    })
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn tw_surface_poll(
    s: *const TwSurface,
    tile: *mut TwSurfaceTile,
    out: *mut TwSurfacePoint,
    cap: usize,
) -> i32 {
    guard(-1, || {
        let Some(surface) = (unsafe { s.as_ref() }) else {
            return -1;
        };
        if tile.is_null() || out.is_null() {
            return -1;
        }
        let polled = surface.0.poll(|points| {
            let fits = points.len() <= cap;
            if fits {
                unsafe { ptr::copy_nonoverlapping(points.as_ptr(), out, points.len()) };
            }
            fits
        });
        match polled {
            Poll::Empty => 0,
            Poll::Ready(done) => {
                unsafe { tile.write(done) };
                1
            }
            Poll::Failed => -1,
        }
    })
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn tw_surface_error(s: *const TwSurface, buf: *mut u8, cap: usize) -> usize {
    guard(0, || {
        let Some(error) = (unsafe { s.as_ref() }).and_then(|surface| surface.0.error()) else {
            return 0;
        };
        if !buf.is_null() {
            unsafe { ptr::copy_nonoverlapping(error.as_ptr(), buf, error.len().min(cap)) };
        }
        error.len()
    })
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn tw_surface_biome(
    s: *const TwSurface,
    id: u32,
    buf: *mut u8,
    cap: usize,
) -> usize {
    guard(0, || {
        if s.is_null() {
            return 0;
        }
        let Some(name) = surface::biome_name(id as usize) else {
            return 0;
        };
        if !buf.is_null() {
            unsafe { ptr::copy_nonoverlapping(name.as_ptr(), buf, name.len().min(cap)) };
        }
        name.len()
    })
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn tw_surface_free(s: *mut TwSurface) {
    if !s.is_null() {
        let handle = unsafe { Box::from_raw(s) };
        guard((), move || drop(handle));
    }
}
