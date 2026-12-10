//! Solana program exercising `msg!` format-string interpolation — the
//! canonical debug-logging idiom in on-chain code.
//!
//! Real Solana programs use:
//!   msg!("balance: {}", balance);
//!   msg!("from {} to {}", src, dst);
//!   msg!("{:?}", account_data);
//!
//! Compiled for the SBF VM, `msg!` formats its arguments and logs the
//! text through the `sol_log_` syscall, so a recording of the compiled
//! program carries the substituted text (`balance: 100`).  Recorded
//! from synthetic register snapshots, the recorder sees no runtime
//! values and records the literal format string (`balance: {}`); it
//! does not guess the arguments from the source text.

#![allow(dead_code)]

/// Stand-in for `solana_msg::msg!`, debug-located at its call site as the real one is.
#[collapse_debuginfo(yes)] macro_rules! msg {
    ($($arg:tt)*) => {{
        sol_log(&format!($($arg)*));
    }};
}

fn compute(balance: i64, delta: i64) -> i64 {
    msg!("balance: {}", balance);
    let new_balance = balance + delta;
    msg!("from {} to {}", balance, new_balance);
    let doubled = new_balance * 2;
    msg!("doubled = {}", doubled);
    doubled
}

pub fn process_instruction() -> i64 {
    compute(100, 50)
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
