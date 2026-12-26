//! macOS counts no thread's read calls, so this program counts its own: it defines the C
//! library's `read` and its kin, which every caller linked into it then reaches first, and each
//! passes on to the library's. A look at a process, which on Linux is a read of `/proc`, counts
//! as one too.

use std::cell::Cell;
use std::ffi::{c_char, c_int, c_void};
use std::sync::atomic::{AtomicUsize, Ordering};

thread_local! {
    static READS: Cell<u64> = const { Cell::new(0) };
}

pub fn made() -> u64 {
    READS.with(Cell::get) + spira_provider_sdk::process::asked()
}

/// The library's own `name`, looked up once.
fn library(at: &AtomicUsize, name: *const c_char) -> usize {
    let known = at.load(Ordering::Relaxed);
    if known != 0 {
        return known;
    }
    // SAFETY: a NUL-terminated name; RTLD_NEXT is the definition after this program's.
    let found = unsafe { libc::dlsym(libc::RTLD_NEXT, name) } as usize;
    assert_ne!(found, 0, "the C library has a read of its own");
    at.store(found, Ordering::Relaxed);
    found
}

macro_rules! counted {
    ($name:ident, $symbol:literal, ($($arg:ident: $ty:ty),*)) => {
        /// # Safety
        /// As the C library's function of this name.
        #[no_mangle]
        pub unsafe extern "C" fn $name($($arg: $ty),*) -> isize {
            static AT: AtomicUsize = AtomicUsize::new(0);
            READS.with(|n| n.set(n.get() + 1));
            // SAFETY: the library's function of this name has this signature.
            let next: unsafe extern "C" fn($($ty),*) -> isize =
                unsafe { std::mem::transmute(library(&AT, $symbol.as_ptr())) };
            // SAFETY: the caller's own arguments, passed on.
            unsafe { next($($arg),*) }
        }
    };
}

counted!(read, c"read", (fd: c_int, buf: *mut c_void, len: usize));
counted!(pread, c"pread", (fd: c_int, buf: *mut c_void, len: usize, at: i64));
counted!(readv, c"readv", (fd: c_int, iov: *const libc::iovec, n: c_int));
