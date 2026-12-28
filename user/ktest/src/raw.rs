//! System calls without the library.

use fe_abi::Errno;

/// Any call with any arguments. The kernel has to survive all of them.
#[cfg(target_os = "none")]
pub fn call(number: usize, a: [usize; 6]) -> Result<usize, Errno> {
    let r: isize;
    // SAFETY: the callers only pass memory that they own for writing, or addresses that are not mapped.
    unsafe {
        core::arch::asm!(
            "svc #0",
            in("x8") number,
            inlateout("x0") a[0] => r,
            in("x1") a[1],
            in("x2") a[2],
            in("x3") a[3],
            in("x4") a[4],
            in("x5") a[5],
            options(nostack),
        );
    }
    if (-4095..0).contains(&r) {
        Err(Errno::from_raw(-r as i32))
    } else {
        Ok(r as usize)
    }
}

#[cfg(not(target_os = "none"))]
pub fn call(_number: usize, _a: [usize; 6]) -> Result<usize, Errno> {
    Err(Errno::ENOSYS)
}
