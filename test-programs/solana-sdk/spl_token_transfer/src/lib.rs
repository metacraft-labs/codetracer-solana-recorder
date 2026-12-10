//! An SPL Token transfer through a cross-program invocation, against the
//! real SDK: `spl_token::instruction::transfer` builds the instruction and
//! `solana_program::program::invoke` sends it to the token program.
//!
//! `entrypoint` builds the accounts itself (the recorder's `record`
//! command passes none) and calls `process_instruction` with them.

#![allow(deprecated)] // `spl_token::instruction` re-exports the interface crate.

use solana_program::{
    account_info::AccountInfo, entrypoint::ProgramResult, msg, program::invoke, pubkey::Pubkey,
};

pub fn process_instruction(
    _program_id: &Pubkey,
    accounts: &[AccountInfo],
    _data: &[u8],
) -> ProgramResult {
    let source = &accounts[0];
    let destination = &accounts[1];
    let authority = &accounts[2];
    let amount: u64 = 1_000;
    let ix = spl_token::instruction::transfer(
        &spl_token::ID,
        source.key,
        destination.key,
        authority.key,
        &[],
        amount,
    )?;
    msg!("transferring {} tokens", amount);
    invoke(&ix, &[source.clone(), destination.clone(), authority.clone()])?;
    Ok(())
}

#[no_mangle]
pub extern "C" fn entrypoint(_input: *mut u8) -> u64 {
    let program_id = Pubkey::new_from_array([7; 32]);
    let keys = [
        Pubkey::new_from_array([1; 32]),
        Pubkey::new_from_array([2; 32]),
        Pubkey::new_from_array([3; 32]),
    ];
    let token = spl_token::ID;
    let mut lamports = [1_000_000u64; 3];
    let mut data = [[0u8; 0]; 3];
    let [l0, l1, l2] = &mut lamports;
    let [d0, d1, d2] = &mut data;
    let accounts = [
        AccountInfo::new(&keys[0], false, true, l0, d0, &token, false),
        AccountInfo::new(&keys[1], false, true, l1, d1, &token, false),
        AccountInfo::new(&keys[2], true, false, l2, d2, &program_id, false),
    ];
    match process_instruction(&program_id, &accounts, &[]) {
        Ok(()) => 0,
        Err(e) => u64::from(e),
    }
}
