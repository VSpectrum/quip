//! macOS Finder "Open With" / double-click file handling.
//!
//! Opening a document from Finder does **not** put the path in `argv` the way a
//! shell launch does — macOS delivers a `kAEOpenDocuments` Apple Event. winit
//! 0.30 does not surface that event, so without this module Quip would launch
//! empty and Finder may show "does not support this file type".
//!
//! Cold launch (Finder starts Quip): AppKit dispatches the open event between
//! `applicationWillFinishLaunching` and `applicationDidFinishLaunching`, via
//! the app delegate's `application:openURLs:`. We observe
//! `NSApplicationWillFinishLaunchingNotification` and inject that method onto
//! winit's delegate class with `class_addMethod`.
//!
//! Warm open (Quip already running): a Carbon `AEInstallEventHandler` for
//! `aevt`/`odoc` receives later open events.
//!
//! Both paths queue paths here; the egui update loop drains them through the
//! same `open_path` path as CLI args and drag-and-drop.

use std::ffi::{c_void, CStr, OsString};
use std::os::raw::{c_char, c_long};
use std::os::unix::ffi::OsStringExt;
use std::path::PathBuf;
use std::sync::{Mutex, OnceLock};

#[repr(C)]
struct AEDesc {
    descriptor_type: u32,
    data_handle: *mut c_void,
}

impl AEDesc {
    const fn null() -> Self {
        AEDesc {
            descriptor_type: 0,
            data_handle: std::ptr::null_mut(),
        }
    }
}

type AEEventHandlerProc =
    extern "C" fn(event: *const AEDesc, reply: *mut AEDesc, refcon: *mut c_void) -> i16;

#[link(name = "CoreServices", kind = "framework")]
extern "C" {
    fn AEInstallEventHandler(
        event_class: u32,
        event_id: u32,
        handler: AEEventHandlerProc,
        refcon: *mut c_void,
        is_sys_handler: u8,
    ) -> i16;

    fn AEGetParamDesc(
        apple_event: *const AEDesc,
        keyword: u32,
        desired_type: u32,
        result: *mut AEDesc,
    ) -> i16;

    fn AECountItems(list: *const AEDesc, count: *mut c_long) -> i16;

    #[allow(clippy::too_many_arguments)]
    fn AEGetNthPtr(
        list: *const AEDesc,
        index: c_long,
        desired_type: u32,
        keyword: *mut u32,
        type_code: *mut u32,
        data_ptr: *mut c_void,
        maximum_size: c_long,
        actual_size: *mut c_long,
    ) -> i16;

    fn AEDisposeDesc(desc: *mut AEDesc) -> i16;
}

type CFNotificationCallback = extern "C" fn(
    center: *mut c_void,
    observer: *mut c_void,
    name: *const c_void,
    object: *const c_void,
    user_info: *const c_void,
);

#[link(name = "CoreFoundation", kind = "framework")]
extern "C" {
    fn CFNotificationCenterGetLocalCenter() -> *mut c_void;
    fn CFNotificationCenterAddObserver(
        center: *mut c_void,
        observer: *const c_void,
        callback: CFNotificationCallback,
        name: *const c_void,
        object: *const c_void,
        suspension_behavior: isize,
    );
    fn CFStringCreateWithCString(
        alloc: *const c_void,
        c_str: *const c_char,
        encoding: u32,
    ) -> *const c_void;
}

const K_CF_STRING_ENCODING_UTF8: u32 = 0x0800_0100;
const CF_NOTIFICATION_DELIVER_IMMEDIATELY: isize = 4;

#[link(name = "objc")]
extern "C" {
    fn objc_msgSend();
    fn objc_getClass(name: *const c_char) -> *mut c_void;
    fn object_getClass(obj: *mut c_void) -> *mut c_void;
    fn sel_registerName(name: *const c_char) -> *const c_void;
    fn class_addMethod(
        cls: *mut c_void,
        name: *const c_void,
        imp: *mut c_void,
        types: *const c_char,
    ) -> u8;
}

/// # Safety
/// `obj` must be a valid Objective-C object (or class) and `sel` a selector it
/// responds to with a no-arg, object-return signature.
unsafe fn msg_obj(obj: *mut c_void, sel: *const c_void) -> *mut c_void {
    let f: unsafe extern "C" fn(*mut c_void, *const c_void) -> *mut c_void =
        std::mem::transmute(objc_msgSend as unsafe extern "C" fn());
    f(obj, sel)
}

const fn fourcc(code: &[u8; 4]) -> u32 {
    ((code[0] as u32) << 24) | ((code[1] as u32) << 16) | ((code[2] as u32) << 8) | (code[3] as u32)
}

fn queue() -> &'static Mutex<Vec<PathBuf>> {
    static Q: OnceLock<Mutex<Vec<PathBuf>>> = OnceLock::new();
    Q.get_or_init(|| Mutex::new(Vec::new()))
}

fn ctx_slot() -> &'static OnceLock<egui::Context> {
    static C: OnceLock<egui::Context> = OnceLock::new();
    &C
}

fn deliver(paths: Vec<PathBuf>) {
    if paths.is_empty() {
        return;
    }
    if let Ok(mut q) = queue().lock() {
        q.extend(paths);
    }
    if let Some(ctx) = ctx_slot().get() {
        ctx.request_repaint();
    }
}

/// Remember the egui context and install the warm-open Apple Event handler.
/// Call once from the eframe app creator.
pub fn set_ctx(ctx: egui::Context) {
    let _ = ctx_slot().set(ctx);
    install_ae_handler();
}

/// Drain paths delivered by Finder since the last call.
pub fn take_opened_files() -> Vec<PathBuf> {
    match queue().lock() {
        Ok(mut q) => std::mem::take(&mut *q),
        Err(_) => Vec::new(),
    }
}

/// Call from `main` before the event loop. Registers the
/// `willFinishLaunching` observer that injects `application:openURLs:`.
pub fn install() {
    static ONCE: std::sync::Once = std::sync::Once::new();
    ONCE.call_once(|| unsafe {
        let name = CFStringCreateWithCString(
            std::ptr::null(),
            c"NSApplicationWillFinishLaunchingNotification".as_ptr(),
            K_CF_STRING_ENCODING_UTF8,
        );
        if name.is_null() {
            log::error!("macOS: couldn't create launch-notification name");
            return;
        }
        CFNotificationCenterAddObserver(
            CFNotificationCenterGetLocalCenter(),
            std::ptr::null(),
            on_will_finish_launching,
            name,
            std::ptr::null(),
            CF_NOTIFICATION_DELIVER_IMMEDIATELY,
        );
    });
}

extern "C" fn on_will_finish_launching(
    _center: *mut c_void,
    _observer: *mut c_void,
    _name: *const c_void,
    _object: *const c_void,
    _user_info: *const c_void,
) {
    unsafe { inject_open_urls_method() };
}

/// # Safety
/// Must run on the main thread with `NSApplication` initialized.
unsafe fn inject_open_urls_method() {
    let app_cls = objc_getClass(c"NSApplication".as_ptr());
    if app_cls.is_null() {
        log::error!("macOS: NSApplication class not found");
        return;
    }
    let app = msg_obj(app_cls, sel_registerName(c"sharedApplication".as_ptr()));
    let delegate = if app.is_null() {
        std::ptr::null_mut()
    } else {
        msg_obj(app, sel_registerName(c"delegate".as_ptr()))
    };
    if delegate.is_null() {
        log::error!("macOS: no app delegate at willFinishLaunching; cold-launch open won't work");
        return;
    }
    let cls = object_getClass(delegate);
    let added = class_addMethod(
        cls,
        sel_registerName(c"application:openURLs:".as_ptr()),
        handle_open_urls as *mut c_void,
        c"v@:@@".as_ptr(),
    );
    if added == 0 {
        log::warn!("macOS: app delegate already implements application:openURLs:");
    }
}

extern "C" fn handle_open_urls(
    _this: *mut c_void,
    _cmd: *const c_void,
    _app: *mut c_void,
    urls: *mut c_void,
) {
    deliver(unsafe { ns_urls_to_paths(urls) });
}

/// # Safety
/// `urls` must be a valid `NSArray` of `NSURL` (or null).
unsafe fn ns_urls_to_paths(urls: *mut c_void) -> Vec<PathBuf> {
    let mut out = Vec::new();
    if urls.is_null() {
        return out;
    }
    let count: unsafe extern "C" fn(*mut c_void, *const c_void) -> usize =
        std::mem::transmute(objc_msgSend as unsafe extern "C" fn());
    let at_index: unsafe extern "C" fn(*mut c_void, *const c_void, usize) -> *mut c_void =
        std::mem::transmute(objc_msgSend as unsafe extern "C" fn());
    let fs_repr: unsafe extern "C" fn(*mut c_void, *const c_void) -> *const c_char =
        std::mem::transmute(objc_msgSend as unsafe extern "C" fn());

    let n = count(urls, sel_registerName(c"count".as_ptr()));
    for i in 0..n {
        let url = at_index(urls, sel_registerName(c"objectAtIndex:".as_ptr()), i);
        if url.is_null() {
            continue;
        }
        let repr = fs_repr(url, sel_registerName(c"fileSystemRepresentation".as_ptr()));
        if repr.is_null() {
            continue;
        }
        let bytes = CStr::from_ptr(repr).to_bytes().to_vec();
        out.push(PathBuf::from(OsString::from_vec(bytes)));
    }
    out
}

fn install_ae_handler() {
    let err = unsafe {
        AEInstallEventHandler(
            fourcc(b"aevt"),
            fourcc(b"odoc"),
            handle_open_documents,
            std::ptr::null_mut(),
            0,
        )
    };
    if err != 0 {
        log::error!("macOS: failed to install open-file handler (AE error {err})");
    }
}

extern "C" fn handle_open_documents(
    event: *const AEDesc,
    _reply: *mut AEDesc,
    _refcon: *mut c_void,
) -> i16 {
    deliver(unsafe { extract_paths(event) });
    0
}

/// # Safety
/// `event` must be a valid AppleEvent pointer (or null).
unsafe fn extract_paths(event: *const AEDesc) -> Vec<PathBuf> {
    let mut out = Vec::new();
    if event.is_null() {
        return out;
    }

    let mut list = AEDesc::null();
    if AEGetParamDesc(event, fourcc(b"----"), fourcc(b"list"), &mut list) != 0 {
        return out;
    }

    let mut count: c_long = 0;
    if AECountItems(&list, &mut count) == 0 {
        for i in 1..=count {
            let mut buf = [0u8; 4096];
            let mut keyword: u32 = 0;
            let mut type_code: u32 = 0;
            let mut actual: c_long = 0;
            let err = AEGetNthPtr(
                &list,
                i,
                fourcc(b"furl"),
                &mut keyword,
                &mut type_code,
                buf.as_mut_ptr() as *mut c_void,
                buf.len() as c_long,
                &mut actual,
            );
            if err == 0 && actual > 0 && (actual as usize) <= buf.len() {
                if let Some(path) = file_url_to_path(&buf[..actual as usize]) {
                    out.push(path);
                }
            }
        }
    }

    AEDisposeDesc(&mut list);
    out
}

fn file_url_to_path(bytes: &[u8]) -> Option<PathBuf> {
    let s = std::str::from_utf8(bytes).ok()?;
    let rest = s.strip_prefix("file://")?;
    let path = &rest[rest.find('/')?..];
    Some(PathBuf::from(OsString::from_vec(percent_decode(path.as_bytes()))))
}

fn percent_decode(bytes: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%' && i + 2 < bytes.len() {
            if let (Some(hi), Some(lo)) = (hex_val(bytes[i + 1]), hex_val(bytes[i + 2])) {
                out.push(hi << 4 | lo);
                i += 3;
                continue;
            }
        }
        out.push(bytes[i]);
        i += 1;
    }
    out
}

fn hex_val(b: u8) -> Option<u8> {
    match b {
        b'0'..=b'9' => Some(b - b'0'),
        b'a'..=b'f' => Some(b - b'a' + 10),
        b'A'..=b'F' => Some(b - b'A' + 10),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn percent_decode_spaces_and_unicode() {
        assert_eq!(percent_decode(b"/tmp/a%20b"), b"/tmp/a b");
        assert_eq!(percent_decode(b"/tmp/%E2%9C%93"), "/tmp/\u{2713}".as_bytes());
        assert_eq!(percent_decode(b"/tmp/%zz"), b"/tmp/%zz");
    }

    #[test]
    fn file_url_parses_local_paths() {
        assert_eq!(
            file_url_to_path(b"file:///Users/me/notes.txt").unwrap(),
            PathBuf::from("/Users/me/notes.txt")
        );
        assert_eq!(
            file_url_to_path(b"file://localhost/tmp/a%20b.log").unwrap(),
            PathBuf::from("/tmp/a b.log")
        );
        assert!(file_url_to_path(b"https://example.com/x").is_none());
    }
}
