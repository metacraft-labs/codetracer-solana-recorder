//! Solana program exercising the binary-log + compute-units sysvar
//! syscalls every Solana program reaches for when it needs structured
//! event emission or BPF VM compute metering:
//!
//!   * `sol_log_data(&[b"event", &payload_bytes])` — Solana's binary log
//!     syscall, distinct from `msg!`.  The runtime tags the trace with
//!     a separate event kind so off-chain indexers can demux structured
//!     events from human-readable `msg!` output.
//!   * `sol_log_compute_units()` — emits the SBF VM's remaining-units
//!     counter for budget visibility.  In real Solana this is a
//!     zero-arg function; in this synthetic-snapshot fixture we expose
//!     the value via a single integer literal arg the recorder parses
//!     out (the SBF VM's actual counter isn't observable from the
//!     synthetic-register pipeline).
//!
//! The strict pin asserts that:
//!
//!   * `sol_log_data!(...)` surfaces with a different `io_kind` than
//!     `msg!(...)` (TraceLogEvent → ioStderr vs Write → ioStdout).
//!   * `sol_log_compute_units!(N)` surfaces as a metadata-style event
//!     whose payload contains the parsed `compute_units_remaining=<N>`
//!     integer.

#![allow(dead_code)]

/// Stand-in for `solana_msg::msg!`.
macro_rules! msg {
    ($($arg:tt)*) => {{
        sol_log(&format!($($arg)*));
    }};
}

/// Stand-in for `solana_program::log::sol_log_data`: passes the
/// `&[&[u8]]` fields to the `sol_log_data` syscall (`log_data` below)
/// when compiled for the SBF VM, so the file builds without the SDK.
macro_rules! sol_log_data {
    ($args:expr) => {{
        log_data($args);
    }};
}

/// Stand-in for `solana_program::log::sol_log_compute_units`.  Real
/// Solana takes no args and reads the BPF VM's remaining-units
/// counter (`log_compute_units` below); the integer literal is only
/// for the recorder's source-pattern matcher, which cannot observe the
/// VM counter when it records synthetic register snapshots.
macro_rules! sol_log_compute_units {
    ($remaining:literal) => {{
        let _ = $remaining; log_compute_units();
    }};
}

/// Top-level test driver.  Each line lives on its own source line so
/// the per-line step events are pin-pointable, and the strict test
/// drives a snapshot stream that visits every line in declaration
/// order.
pub fn process_instruction() -> u64 {
    let payload: u64 = 42;
    msg!("about to log binary event");
    sol_log_data!(&[b"event".as_slice(), &payload.to_le_bytes()]);
    sol_log_compute_units!(199500);
    payload
}

/// `msg!`'s output channel: the `sol_log_` syscall when compiled for the
/// SBF VM (what `solana_program::log::sol_log` calls), nothing elsewhere.
fn sol_log(message: &str) {
    #[cfg(target_os = "solana")]
    {
        extern "C" {
            fn sol_log_(message: *const u8, len: u64);
        }
        unsafe { sol_log_(message.as_ptr(), message.len() as u64) };
    }
    #[cfg(not(target_os = "solana"))]
    let _ = message;
}

/// `sol_log_data!`'s output channel: the `sol_log_data` syscall when
/// compiled for the SBF VM (what `solana_program::log::sol_log_data`
/// calls), nothing elsewhere.
fn log_data(fields: &[&[u8]]) {
    #[cfg(target_os = "solana")]
    {
        extern "C" {
            fn sol_log_data(fields: *const u8, len: u64);
        }
        unsafe { sol_log_data(fields.as_ptr() as *const u8, fields.len() as u64) };
    }
    #[cfg(not(target_os = "solana"))]
    let _ = fields;
}

/// `sol_log_compute_units!`'s output channel: the `sol_log_compute_units_`
/// syscall when compiled for the SBF VM, nothing elsewhere.
fn log_compute_units() {
    #[cfg(target_os = "solana")]
    {
        extern "C" {
            fn sol_log_compute_units_();
        }
        unsafe { sol_log_compute_units_() };
    }
}
