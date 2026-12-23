//! Pass full RGBA frames by ownership to the Linux texture plugin. Each
//! texture has a displayed buffer and one replaceable pending buffer.
use super::{c_void, Symbol, TEXTURE_RGBA_RENDERER_PLUGIN};
use std::{mem, ptr, sync::OnceLock};

type Exchange = unsafe extern "C" fn(*mut c_void, *mut *mut c_void) -> *const u8;
type Publish = unsafe extern "C" fn(usize, u32, u32, *mut c_void, Exchange);

/// The plugin calls this while holding its texture lock. A slot starts null
/// and is only ever passed back to this function. Null input releases it.
unsafe extern "C" fn exchange(input: *mut c_void, slot: *mut *mut c_void) -> *const u8 {
    let slot = unsafe { &mut *slot };
    if input.is_null() {
        if !slot.is_null() {
            let boxed = mem::replace(slot, ptr::null_mut());
            drop(unsafe { Box::from_raw(boxed.cast::<Vec<u8>>()) });
        }
        return ptr::null();
    }
    if slot.is_null() {
        *slot = Box::into_raw(Box::<Vec<u8>>::default()).cast();
    }
    // The caller holds exclusive access to the source for this synchronous
    // call. The render thread only sees a slot after it has been published.
    let output = unsafe { &mut *slot.cast::<Vec<u8>>() };
    mem::swap(output, unsafe { &mut *input.cast::<Vec<u8>>() });
    output.as_ptr()
}

pub(super) fn present(texture: usize, rgba: &mut scrap::ImageRgb) -> bool {
    static PUBLISH: OnceLock<Option<Symbol<'static, Publish>>> = OnceLock::new();
    let Some(publish) = PUBLISH.get_or_init(|| {
        let library = TEXTURE_RGBA_RENDERER_PLUGIN.as_ref().ok()?;
        unsafe { library.symbol::<Publish>("DirectDeskSwapRgbaV1").ok() }
    }) else {
        return false;
    };

    if rgba.w == 0
        || rgba.h == 0
        || rgba.w > 16384
        || rgba.h > 16384
        || rgba.raw.len() != rgba.w * rgba.h * 4
    {
        return false;
    }
    // Only the opaque slot outlives this call. The plugin never retains
    // the borrowed address of the decoder's Vec.
    unsafe {
        publish(
            texture,
            rgba.w as u32,
            rgba.h as u32,
            ptr::from_mut(&mut rgba.raw).cast(),
            exchange,
        );
    }
    true
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rotating_texture_recycles_only_retired_pixels_and_releases_both_slots() {
        let mut displayed = ptr::null_mut();
        let mut pending = ptr::null_mut();
        let mut rgba = vec![1u8; 16];
        let first = rgba.as_ptr();
        unsafe {
            let address = exchange(ptr::from_mut(&mut rgba).cast(), &mut pending);
            assert_eq!(address, first);
            mem::swap(&mut displayed, &mut pending);
            rgba.resize(32, 2);
            let second = rgba.as_ptr();
            exchange(ptr::from_mut(&mut rgba).cast(), &mut pending);
            rgba.resize(64, 3);
            let current = exchange(ptr::from_mut(&mut rgba).cast(), &mut pending);
            assert_eq!(rgba.as_ptr(), second);
            assert_eq!(*address, 1);
            assert_eq!(*current, 3);
            mem::swap(&mut displayed, &mut pending);
            exchange(ptr::from_mut(&mut rgba).cast(), &mut pending);
            assert_eq!(rgba.as_ptr(), first);
            for slot in [&mut displayed, &mut pending] {
                assert!(exchange(ptr::null_mut(), slot).is_null());
                assert!(slot.is_null());
                assert!(exchange(ptr::null_mut(), slot).is_null());
            }
        }
    }
}
