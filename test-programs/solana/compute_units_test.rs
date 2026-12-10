//! Solana program that spends compute units on syscalls between two
//! `sol_log_compute_units()` reports, so the units it has left can be
//! compared with what the on-chain runtime reports for the same program.
//!
//! Each syscall below has its own charge in the runtime's cost table:
//!
//!   * `sol_log_`: the syscall base cost, or one unit per byte when the
//!     message is longer than that;
//!   * `sol_log_64_` and `sol_log_pubkey`: a flat cost each;
//!   * `sol_memcpy_`, `sol_memmove_`, `sol_memset_`, `sol_memcmp_`: the
//!     mem-op base cost, or one unit per `cpi_bytes_per_unit` bytes when
//!     that is more;
//!   * `sol_sha256`: a base cost, then per slice the mem-op base cost or
//!     one unit per two bytes, whichever is more;
//!   * `sol_log_data`: the syscall base cost, once more per field, and
//!     one unit per logged byte;
//!   * `sol_log_compute_units_`: the syscall base cost, charged before it
//!     reads the meter.
//!
//! The buffers are large enough that the per-byte terms, not the base
//! costs, decide the charge of the log, copy and hash calls.

#![allow(dead_code)]

/// Bytes the mem ops and the hash work on: 5000 / 250 = 20 units per
/// mem op, 5000 / 2 = 2500 units for the hashed slice.
const LEN: usize = 5000;

/// Longer than the 100-unit syscall base cost, so `sol_log_` charges
/// one unit per byte (123).
const LONG_MESSAGE: &str = "compute units: this message is longer than one hundred bytes, \
so sol_log_ charges one unit per byte, not its flat base cost";

pub fn spend_and_report() -> u64 {
    report();
    log(LONG_MESSAGE);
    log_u64(1, 2, 3, 4, 5);
    let key = [7u8; 32];
    log_key(&key);
    let src = vec![3u8; LEN];
    let mut dst = vec![0u8; LEN];
    copy(&mut dst, &src);
    shift(&mut dst);
    fill(&mut dst, 9);
    let order = compare(&dst, &src);
    let digest = sha256(&[b"compute", &dst]);
    log_data(&[b"spent", &digest]);
    report();
    digest[0] as u64 + order as u64
}

#[cfg(target_os = "solana")]
extern "C" {
    fn sol_log_(message: *const u8, len: u64);
    fn sol_log_64_(a: u64, b: u64, c: u64, d: u64, e: u64);
    fn sol_log_pubkey(key: *const u8);
    fn sol_log_compute_units_();
    fn sol_log_data(fields: *const u8, len: u64);
    fn sol_memcpy_(dst: *mut u8, src: *const u8, n: u64);
    fn sol_memmove_(dst: *mut u8, src: *const u8, n: u64);
    fn sol_memset_(dst: *mut u8, val: u8, n: u64);
    fn sol_memcmp_(s1: *const u8, s2: *const u8, n: u64, result: *mut i32);
    fn sol_sha256(vals: *const u8, len: u64, result: *mut u8) -> u64;
}

fn report() {
    #[cfg(target_os = "solana")]
    unsafe {
        sol_log_compute_units_()
    };
}

fn log(message: &str) {
    #[cfg(target_os = "solana")]
    unsafe {
        sol_log_(message.as_ptr(), message.len() as u64)
    };
    #[cfg(not(target_os = "solana"))]
    let _ = message;
}

fn log_u64(a: u64, b: u64, c: u64, d: u64, e: u64) {
    #[cfg(target_os = "solana")]
    unsafe {
        sol_log_64_(a, b, c, d, e)
    };
    #[cfg(not(target_os = "solana"))]
    let _ = (a, b, c, d, e);
}

fn log_key(key: &[u8; 32]) {
    #[cfg(target_os = "solana")]
    unsafe {
        sol_log_pubkey(key.as_ptr())
    };
    #[cfg(not(target_os = "solana"))]
    let _ = key;
}

fn log_data(fields: &[&[u8]]) {
    #[cfg(target_os = "solana")]
    unsafe {
        sol_log_data(fields.as_ptr() as *const u8, fields.len() as u64)
    };
    #[cfg(not(target_os = "solana"))]
    let _ = fields;
}

fn copy(dst: &mut [u8], src: &[u8]) {
    #[cfg(target_os = "solana")]
    unsafe {
        sol_memcpy_(dst.as_mut_ptr(), src.as_ptr(), dst.len() as u64)
    };
    #[cfg(not(target_os = "solana"))]
    dst.copy_from_slice(src);
}

/// Move all but the first byte one place left (overlapping ranges).
fn shift(buf: &mut [u8]) {
    let n = buf.len() - 1;
    #[cfg(target_os = "solana")]
    unsafe {
        sol_memmove_(buf.as_mut_ptr(), buf.as_ptr().add(1), n as u64)
    };
    #[cfg(not(target_os = "solana"))]
    buf.copy_within(1.., 0);
    let _ = n;
}

fn fill(buf: &mut [u8], val: u8) {
    #[cfg(target_os = "solana")]
    unsafe {
        sol_memset_(buf.as_mut_ptr(), val, buf.len() as u64)
    };
    #[cfg(not(target_os = "solana"))]
    buf.fill(val);
}

fn compare(a: &[u8], b: &[u8]) -> i32 {
    let mut result = 0i32;
    #[cfg(target_os = "solana")]
    unsafe {
        sol_memcmp_(a.as_ptr(), b.as_ptr(), a.len() as u64, &mut result)
    };
    #[cfg(not(target_os = "solana"))]
    {
        result = a.cmp(b) as i32;
    }
    result
}

fn sha256(slices: &[&[u8]]) -> [u8; 32] {
    let mut digest = [0u8; 32];
    #[cfg(target_os = "solana")]
    unsafe {
        sol_sha256(
            slices.as_ptr() as *const u8,
            slices.len() as u64,
            digest.as_mut_ptr(),
        )
    };
    #[cfg(not(target_os = "solana"))]
    let _ = slices;
    digest
}
