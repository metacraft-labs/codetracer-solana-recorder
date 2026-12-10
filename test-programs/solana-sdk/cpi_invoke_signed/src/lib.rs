//! A PDA-signed cross-program invocation against the real SDK:
//! `solana_program::program::invoke_signed` of the System Program's
//! `CreateAccount` instruction (`solana_system_interface`), signed by a
//! `Pubkey::find_program_address` PDA with an `&[&[&[u8]]]` seed array.
//!
//! `entrypoint` builds the accounts itself (the recorder's `record`
//! command passes none) and calls `process_instruction` with them.

use solana_program::{
    account_info::AccountInfo, entrypoint::ProgramResult, msg, program::invoke_signed,
    pubkey::Pubkey,
};
use solana_system_interface::instruction::create_account;

pub fn process_instruction(
    program_id: &Pubkey,
    accounts: &[AccountInfo],
    _data: &[u8],
) -> ProgramResult {
    let payer = &accounts[0];
    let vault = &accounts[1];
    let seeds: [&[u8]; 2] = [b"vault", payer.key.as_ref()];
    let (pda, bump) = Pubkey::find_program_address(&seeds, program_id);
    let bump_seed: [u8; 1] = [bump];
    let signer_seeds: [&[&[u8]]; 1] = [&[b"vault", payer.key.as_ref(), &bump_seed]];
    let ix = create_account(payer.key, &pda, 1_000_000, 64, program_id);
    msg!("invoking system_program::create_account via PDA signer");
    invoke_signed(&ix, &[payer.clone(), vault.clone()], &signer_seeds)?;
    Ok(())
}

#[no_mangle]
pub extern "C" fn entrypoint(_input: *mut u8) -> u64 {
    let program_id = Pubkey::new_from_array([7; 32]);
    let payer_key = Pubkey::new_from_array([1; 32]);
    let vault_key = Pubkey::new_from_array([2; 32]);
    let system = solana_system_interface::program::ID;
    let (mut payer_lamports, mut vault_lamports) = (10_000_000u64, 0u64);
    let (mut payer_data, mut vault_data) = ([0u8; 0], [0u8; 0]);
    let accounts = [
        AccountInfo::new(&payer_key, true, true, &mut payer_lamports, &mut payer_data, &system, false),
        AccountInfo::new(&vault_key, false, true, &mut vault_lamports, &mut vault_data, &system, false),
    ];
    match process_instruction(&program_id, &accounts, &[]) {
        Ok(()) => 0,
        Err(e) => u64::from(e),
    }
}
