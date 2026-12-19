//! The Objective-C runtime pieces shared by Foundation calls and UIKit reads.

use std::ffi::{
   CStr,
   c_char,
   c_void,
};

pub type Id = *mut c_void;
pub type Sel = *mut c_void;

#[link(name = "objc")]
unsafe extern "C" {
   pub fn objc_getClass(name: *const c_char) -> Id;
   pub fn sel_registerName(name: *const c_char) -> Sel;
   pub fn objc_msgSend();
   pub fn objc_autoreleasePoolPush() -> *mut c_void;
   pub fn objc_autoreleasePoolPop(pool: *mut c_void);
}

pub fn class(name: &CStr) -> Id {
   // SAFETY: a lookup by NUL-terminated class name, nil when missing.
   unsafe { objc_getClass(name.as_ptr()) }
}

pub fn sel(name: &CStr) -> Sel {
   // SAFETY: registers or finds a selector by NUL-terminated name.
   unsafe { sel_registerName(name.as_ptr()) }
}
