//! A minimal Anchor program against the real framework (`anchor-lang`):
//! `#[program]` with one `initialize(ctx: Context<Initialize>, value)`
//! handler, a `#[derive(Accounts)]` context and an `#[account]` state
//! type.  Anchor's generated dispatch (`entry`, the 8-byte instruction
//! discriminator, account validation, the `__global::initialize` shim)
//! runs before the user's handler.
//!
//! `entrypoint` builds the accounts and the instruction data itself (the
//! recorder's `record` command passes none) and calls Anchor's `entry`.

use anchor_lang::prelude::*;

declare_id!("Fg6PaFpoGXkYsidMpWTK6W2BeZ7FEfcYkg476zPFsLnS");

#[program]
pub mod my_program {
    use super::*;

    pub fn initialize(ctx: Context<Initialize>, value: u64) -> Result<()> {
        let state = &mut ctx.accounts.state;
        state.value = value;
        msg!("initialized with {}", value);
        Ok(())
    }
}

#[derive(Accounts)]
pub struct Initialize<'info> {
    #[account(mut)]
    pub state: Account<'info, MyState>,
    pub authority: Signer<'info>,
}

#[account]
pub struct MyState {
    pub value: u64,
}

/// `sha256("global:initialize")[..8]`, Anchor's discriminator of the
/// `initialize` instruction.
const INITIALIZE: [u8; 8] = [175, 175, 109, 31, 13, 152, 155, 237];

#[no_mangle]
pub extern "C" fn entrypoint(_input: *mut u8) -> u64 {
    let state_key = Pubkey::new_from_array([1; 32]);
    let authority_key = Pubkey::new_from_array([2; 32]);
    let system = Pubkey::default();
    let (mut state_lamports, mut authority_lamports) = (1_000_000u64, 1_000_000u64);
    let mut state_data = [0u8; 16];
    state_data[..8].copy_from_slice(MyState::DISCRIMINATOR);
    let mut authority_data = [0u8; 0];
    let accounts = [
        AccountInfo::new(&state_key, false, true, &mut state_lamports, &mut state_data, &ID, false),
        AccountInfo::new(&authority_key, true, false, &mut authority_lamports, &mut authority_data, &system, false),
    ];
    let mut data = [0u8; 16];
    data[..8].copy_from_slice(&INITIALIZE);
    data[8..].copy_from_slice(&42u64.to_le_bytes());
    match entry(&ID, &accounts, &data) {
        Ok(()) => 0,
        Err(e) => u64::from(e),
    }
}
