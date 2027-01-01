//! The real SBF VM path, under test, against pinned mainnet transactions.
//!
//! Each fixture under `tests/fixtures/onchain/` is a replay bundle built by
//! `codetracer-solana-recorder replay --signature <sig>` on 2026-10-20: the
//! transaction's wire bytes and the cluster's recorded metadata, the program
//! code, sysvars and feature accounts, and every account the transaction
//! names in its CURRENT state at capture time. The tests need no network and
//! no toolchain beyond cargo, so none of them can skip.
//!
//! * `p-token-transfer` — slot 459241795, a token transfer through SPL Token
//!   (p-token), 76 SBF instructions, no CPI.
//! * `ata-create-cpi` — slot 459244245, two Associated Token Account
//!   instructions whose first makes four CPIs (three into SPL Token, one into
//!   the System program, a builtin), followed by three SPL Token instructions.
//!
//! Current state is a later POST-state for every account those transactions
//! wrote, so the bundles as pinned are the stale-prestate case the divergence
//! check exists to catch. The control for each is the same bundle with the
//! pre-facts the chain recorded (lamports from `preBalances`, token amounts
//! from `preTokenBalances`) written over the stale values. For these two
//! transactions those are the only fields that changed since, and the replay
//! then agrees with every fact the chain recorded, including compute units
//! and the full log. The patch is a test construction, not a prestate route:
//! nothing outside this file applies it.

use std::path::PathBuf;

use base64::Engine as _;
use codetracer_solana_recorder::onchain::bundle::{ReplayBundle, read_bundle};
use codetracer_solana_recorder::onchain::engine::{Replay, TxExecution, TxOutcome};
use codetracer_solana_recorder::onchain::oracle::{self, Cause, Status, Verdict};

fn fixture(name: &str) -> ReplayBundle {
    let dir = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/onchain");
    // A bundle over the 1024 KB commit ceiling (a large program's code) is
    // committed gzipped, and read here exactly as `read_bundle` reads JSON.
    let gz = dir.join(format!("{name}.bundle.json.gz"));
    if gz.exists() {
        use std::io::Read;
        let mut text = String::new();
        flate2::read::GzDecoder::new(std::fs::File::open(&gz).expect("fixture opens"))
            .read_to_string(&mut text)
            .expect("fixture gunzips");
        let dest = tempfile::NamedTempFile::new().expect("temp file");
        std::fs::write(dest.path(), text).expect("temp file writes");
        return read_bundle(dest.path()).expect("fixture bundle reads");
    }
    read_bundle(&dir.join(format!("{name}.bundle.json"))).expect("fixture bundle reads")
}

fn run(bundle: &ReplayBundle) -> (TxExecution, Verdict) {
    let mut replay = Replay::new(bundle).expect("replay builds");
    let tx = &bundle.transactions[0];
    match replay.execute(tx).expect("replay executes") {
        TxOutcome::Executed(exec) => {
            let verdict = oracle::check(&exec, tx.meta.as_ref());
            (*exec, verdict)
        }
        TxOutcome::NotExecuted(n) => panic!("not executed: {}", n.reason),
    }
}

/// The bundle with the chain's recorded pre-facts written over its stale
/// account state (see the module comment).
fn with_recorded_prefacts(bundle: &ReplayBundle, keys: &[String]) -> ReplayBundle {
    let mut patched = bundle.clone();
    let meta = bundle.transactions[0].meta.clone().unwrap();
    let pre: Vec<u64> = meta["preBalances"]
        .as_array()
        .unwrap()
        .iter()
        .map(|v| v.as_u64().unwrap())
        .collect();
    for (key, lamports) in keys.iter().zip(&pre) {
        let entry = patched
            .accounts
            .iter_mut()
            .find(|a| &a.pubkey == key)
            .expect("every key is in the bundle");
        entry.lamports = *lamports;
    }
    for tb in meta["preTokenBalances"].as_array().unwrap() {
        let key = &keys[tb["accountIndex"].as_u64().unwrap() as usize];
        let amount: u64 = tb["uiTokenAmount"]["amount"]
            .as_str()
            .unwrap()
            .parse()
            .unwrap();
        let entry = patched
            .accounts
            .iter_mut()
            .find(|a| &a.pubkey == key)
            .unwrap();
        let mut data = entry.data_bytes().unwrap();
        data[64..72].copy_from_slice(&amount.to_le_bytes());
        entry.data = base64::engine::general_purpose::STANDARD.encode(&data);
    }
    patched
}

fn failed(v: &Verdict) -> Vec<&'static str> {
    v.facts
        .iter()
        .filter(|f| !f.matched)
        .map(|f| f.name)
        .collect()
}

const EXECUTION_FACTS: &[&str] = &[
    "err",
    "computeUnitsConsumed",
    "fee",
    "logMessages",
    "innerInstructions",
    "returnData",
];

#[test]
fn test_a_stale_prestate_replay_is_caught_as_divergent() {
    for name in ["p-token-transfer", "ata-create-cpi"] {
        let bundle = fixture(name);
        let (exec, stale) = run(&bundle);
        assert_eq!(stale.status, Status::Divergent, "{name}: {:?}", stale.facts);
        assert_eq!(stale.cause, Some(Cause::Prestate), "{name}");
        assert!(failed(&stale).contains(&"preBalances"), "{name}");

        // Control: the same transaction on the chain's own prestate matches,
        // so the check detects exactly the stale state and not something else.
        let (_, good) = run(&with_recorded_prefacts(&bundle, &exec.account_keys));
        assert_eq!(good.status, Status::Match, "{name}: {:?}", good.facts);
        assert!(good.cause.is_none());
    }
}

#[test]
fn test_the_real_vm_reproduces_every_recorded_execution_fact() {
    for name in ["p-token-transfer", "ata-create-cpi"] {
        let bundle = fixture(name);
        let (exec, _) = run(&bundle);
        let (exec, verdict) = run(&with_recorded_prefacts(&bundle, &exec.account_keys));
        for fact in EXECUTION_FACTS {
            let f = verdict
                .facts
                .iter()
                .find(|f| f.name == *fact)
                .unwrap_or_else(|| panic!("{name}: {fact} was not compared"));
            assert!(f.matched, "{name}: {fact}: {:?}", f.detail);
        }
        // The register trace is the VM's own: every SBF invocation has one,
        // and every builtin has none.
        for r in &exec.instructions {
            let builtin = r.program_id == "11111111111111111111111111111111"
                || r.program_id.starts_with("ComputeBudget");
            assert_eq!(r.registers.is_none(), builtin, "{name}: {}", r.program_id);
        }
    }
}

#[test]
fn test_the_vm_path_test_fails_when_the_vm_path_breaks() {
    // The defect: the instruction at the SPL Token executable's entrypoint is
    // overwritten with `exit` (0x95). The program then returns at its first
    // step on the real VM, so a suite that runs the real path must see the
    // execution differ.
    let bundle = fixture("p-token-transfer");
    let (exec, _) = run(&bundle);
    let good = with_recorded_prefacts(&bundle, &exec.account_keys);
    let (_, control) = run(&good);
    assert_eq!(control.status, Status::Match, "{:?}", control.facts);

    let mut broken = good.clone();
    let programdata = broken
        .accounts
        .iter_mut()
        .find(|a| a.owner == "BPFLoaderUpgradeab1e11111111111111111111111" && !a.executable)
        .expect("the SPL Token programdata account");
    let mut data = programdata.data_bytes().unwrap();
    let elf = &data[45..];
    let entry = entrypoint_offset(elf).expect("the ELF entrypoint lies in .text");
    data[45 + entry..45 + entry + 8].copy_from_slice(&[0x95, 0, 0, 0, 0, 0, 0, 0]);
    programdata.data = base64::engine::general_purpose::STANDARD.encode(&data);

    let (_, verdict) = run(&broken);
    assert_eq!(verdict.status, Status::Divergent, "{:?}", verdict.facts);
    assert_eq!(verdict.cause, Some(Cause::Execution));
}

/// The divergence corpus, two cells the published
/// window does not reach, each a bundle a live forward capture kept on
/// 2026-11-12 with the exact prestate it held, so neither is patched:
///
/// * `failed-compute-exhausted` FAILED on chain (`ComputationalBudgetExceeded`).
///   A failed transaction still pays its fee. LiteSVM 0.18 withdraws it, and
///   the engine used to withdraw it again, so the payer came back short by
///   exactly the fee, and every failed mainnet transaction was `divergent`.
/// * `cpi-reentrant` invokes another program at depth 2 while a program is
///   already on the stack.
/// * `v0-custom-error` is a v0 message that FAILED on chain with the program's
///   own error (`Custom(5)` in instruction 3), kept by a later capture.
/// * `cpi-depth3` is a v0 message whose invocations nest three deep.
/// * `precompile-ed25519` is a v1 message that alternates the Ed25519
///   signature-verify precompile with the program it vouches for, three times.
///   A precompile writes no `invoke` log, so the replay's own instruction list
///   is what shows it ran.
/// * `v0-lookup-table` is a v0 message that loads two of its addresses
///   through an address lookup table, kept by a capture that carries the
///   table as prestate.
#[test]
fn test_the_pinned_corpus_replays_to_match() {
    for name in [
        "failed-compute-exhausted",
        "cpi-reentrant",
        "v0-custom-error",
        "cpi-depth3",
        "precompile-ed25519",
        "v0-lookup-table",
    ] {
        let bundle = fixture(name);
        let (_, verdict) = run(&bundle);
        assert_eq!(verdict.status, Status::Match, "{name}: {:?}", verdict.facts);
        assert!(verdict.cause.is_none(), "{name}");
    }
    let (exec, _) = run(&fixture("precompile-ed25519"));
    let ran = exec
        .instructions
        .iter()
        .filter(|i| i.program_id == "Ed25519SigVerify111111111111111111111111111")
        .count();
    assert_eq!(ran, 3, "the precompile runs once per signed instruction");
    // The fee, paid once, read off the chain's own record rather than restated.
    let bundle = fixture("failed-compute-exhausted");
    let (exec, _) = run(&bundle);
    let meta = bundle.transactions[0].meta.as_ref().unwrap();
    assert!(
        exec.error.is_some(),
        "the transaction failed on chain and must fail here"
    );
    let chain_post = meta["postBalances"][0].as_u64().unwrap();
    let chain_pre = meta["preBalances"][0].as_u64().unwrap();
    let fee = meta["fee"].as_u64().unwrap();
    assert_eq!(
        chain_pre - chain_post,
        fee,
        "on chain the payer paid the fee and nothing else"
    );
    let ours = exec.post_accounts[0].as_ref().map(|a| a.lamports);
    assert_eq!(
        ours,
        Some(chain_post),
        "the replay's payer after the failure"
    );
}

/// A prestate-caused and an execution-caused
/// divergence are told apart in ONE run, and counted per cause. The two
/// injections are the two defects the arms above inject separately: the head
/// state in place of the transaction's own, and `exit` written over the SPL
/// Token entrypoint on the chain's own prestate.
#[test]
fn test_divergence_causes_are_classified_not_merely_counted() {
    let bundle = fixture("p-token-transfer");
    let (exec, stale_verdict) = run(&bundle);
    let good = with_recorded_prefacts(&bundle, &exec.account_keys);

    let break_entrypoint = |b: &ReplayBundle| {
        let mut broken = b.clone();
        let programdata = broken
            .accounts
            .iter_mut()
            .find(|a| a.owner == "BPFLoaderUpgradeab1e11111111111111111111111" && !a.executable)
            .expect("the SPL Token programdata account");
        let mut data = programdata.data_bytes().unwrap();
        let entry = entrypoint_offset(&data[45..]).expect("the ELF entrypoint lies in .text");
        data[45 + entry..45 + entry + 8].copy_from_slice(&[0x95, 0, 0, 0, 0, 0, 0, 0]);
        programdata.data = base64::engine::general_purpose::STANDARD.encode(&data);
        broken
    };

    let verdicts = [
        ("stale prestate", stale_verdict),
        (
            "broken VM on the chain's prestate",
            run(&break_entrypoint(&good)).1,
        ),
        ("both defects", run(&break_entrypoint(&bundle)).1),
        ("neither (control)", run(&good).1),
    ];
    let causes: Vec<Option<Cause>> = verdicts.iter().map(|(_, v)| v.cause.clone()).collect();
    assert_eq!(
        causes,
        vec![
            Some(Cause::Prestate),
            Some(Cause::Execution),
            // A wrong prestate makes every later difference unattributable, so
            // the oracle names the prestate when both are present.
            Some(Cause::Prestate),
            None,
        ],
        "{:?}",
        verdicts
            .iter()
            .map(|(n, v)| (n, &v.status, &v.cause))
            .collect::<Vec<_>>()
    );
    // Counted per cause, not as one "divergent" figure.
    let per_cause = |c: Cause| causes.iter().filter(|x| x.as_ref() == Some(&c)).count();
    assert_eq!(per_cause(Cause::Prestate), 2);
    assert_eq!(per_cause(Cause::Execution), 1);
    assert_eq!(verdicts[3].1.status, Status::Match);
}

/// The Clock a slot executes under is `clock_time` when the bundle carries
/// it, and `block_time` only when it does not. `cpi-reentrant` is a Phoenix
/// Eternal self-CPI whose event records `Clock::unix_timestamp` at byte 17.
/// Its slot and its parent share a second, so both fields agree on chain. Here
/// `block_time` is moved one second ahead, which is what every slot whose
/// second differs from its parent's looks like.
#[test]
fn test_the_clock_is_the_slots_clock_time_not_its_block_time() {
    let original = fixture("cpi-reentrant");
    let t = original.transactions[0]
        .block_time
        .expect("the fixture has a block time");

    let mut ahead = original.clone();
    ahead.transactions[0].block_time = Some(t + 1);
    ahead.transactions[0].clock_time = Some(t);
    let (_, with_clock_time) = run(&ahead);
    assert_eq!(
        with_clock_time.status,
        Status::Match,
        "{:?}",
        with_clock_time.facts
    );

    // Control: with no clock_time the replay falls back to block_time, and the
    // event's timestamp is one second ahead of the chain's.
    ahead.transactions[0].clock_time = None;
    let (_, without) = run(&ahead);
    assert_eq!(without.status, Status::Divergent);
    let detail = without
        .facts
        .iter()
        .find(|f| f.name == "innerInstructions")
        .and_then(|f| f.detail.clone())
        .unwrap_or_default();
    assert!(detail.contains("first differs at byte 17"), "{detail}");
}

/// An inner-instruction divergence names the first differing byte with both
/// sides' bytes, so it can be diagnosed from the verdict alone. It found the
/// Clock's timestamp one second off in a self-CPI event on 2026-11-12. The
/// chain's recorded inner instruction is changed in one byte here, and
/// everything else is the chain's own.
#[test]
fn test_an_inner_instruction_divergence_names_the_differing_byte() {
    let bundle = fixture("ata-create-cpi");
    let (exec, _) = run(&bundle);
    let mut good = with_recorded_prefacts(&bundle, &exec.account_keys);
    let (_, control) = run(&good);
    assert_eq!(control.status, Status::Match, "{:?}", control.facts);

    let meta = good.transactions[0].meta.as_mut().unwrap();
    let (group, k, at) = meta["innerInstructions"]
        .as_array()
        .unwrap()
        .iter()
        .enumerate()
        .find_map(|(g, grp)| {
            grp["instructions"]
                .as_array()
                .unwrap()
                .iter()
                .enumerate()
                .find_map(|(k, ii)| {
                    let d = bs58::decode(ii["data"].as_str()?).into_vec().ok()?;
                    (!d.is_empty()).then_some((g, k, d.len() - 1))
                })
        })
        .expect("an inner instruction with data");
    let ii = &mut meta["innerInstructions"][group]["instructions"][k];
    let mut data = bs58::decode(ii["data"].as_str().unwrap())
        .into_vec()
        .unwrap();
    data[at] ^= 0xff;
    ii["data"] = serde_json::Value::String(bs58::encode(&data).into_string());

    let (_, verdict) = run(&good);
    assert_eq!(verdict.status, Status::Divergent);
    let detail = verdict
        .facts
        .iter()
        .find(|f| f.name == "innerInstructions")
        .and_then(|f| f.detail.clone())
        .expect("innerInstructions carries a detail");
    assert!(
        detail.contains(&format!("first differs at byte {at}")),
        "{detail}"
    );
    assert!(detail.contains(&format!("{:02x}", data[at])), "{detail}");
}

#[test]
fn test_a_cpi_target_appears_in_the_trace() {
    let bundle = fixture("ata-create-cpi");
    let (exec, _) = run(&bundle);
    let ata = "ATokenGPvbdGVxr1b2hvZbsiqW5xWH25efTNsLJA8knL";
    let token = "TokenkegQfeZyiNwAJbNbGKPFXCWuBvf9Ss623VQ5DA";
    let first = &exec.instructions[0];
    assert_eq!(first.program_id, ata);
    let children: Vec<_> = exec
        .instructions
        .iter()
        .filter(|r| r.caller == Some(first.index_in_trace))
        .collect();
    assert_eq!(
        children
            .iter()
            .map(|r| r.program_id.as_str())
            .collect::<Vec<_>>(),
        [token, "11111111111111111111111111111111", token, token],
    );
    // The callee's steps are the callee's own register trace, not the caller's.
    assert!(
        children[0]
            .registers
            .as_ref()
            .is_some_and(|r| !r.is_empty())
    );

    // Control: the transfer makes no CPI, and every invocation is top-level.
    let (plain, _) = run(&fixture("p-token-transfer"));
    assert!(plain.instructions.iter().all(|r| r.caller.is_none()));
}

#[test]
fn test_a_check_with_nothing_to_compare_fails() {
    let mut bundle = fixture("p-token-transfer");
    let (exec, _) = run(&bundle);
    let verdict = oracle::check(&exec, None);
    assert_eq!(verdict.status, Status::Unchecked);

    // Control: with the facts present the same execution gets a verdict.
    bundle.transactions[0].meta = fixture("p-token-transfer").transactions[0].meta.clone();
    let (_, v) = run(&bundle);
    assert_ne!(v.status, Status::Unchecked);
}

#[test]
fn test_an_account_the_replay_does_not_hold_refuses_execution() {
    let mut bundle = fixture("p-token-transfer");
    // Drop the sender's token account: the replay must refuse, not read it as
    // nonexistent.
    let (exec, _) = run(&bundle);
    let victim = exec.account_keys[1].clone();
    bundle.accounts.retain(|a| a.pubkey != victim);
    let mut replay = Replay::new(&bundle).unwrap();
    match replay.execute(&bundle.transactions[0]).unwrap() {
        TxOutcome::NotExecuted(n) => {
            assert!(n.reason.starts_with("prestate-unavailable"), "{}", n.reason);
            assert!(n.reason.contains(&victim));
        }
        TxOutcome::Executed(_) => panic!("executed with an account it does not hold"),
    }
}

/// A lookup table is prestate like any account the message names. Without
/// it the runtime fails the transaction with `AddressLookupTableNotFound`
/// before any instruction runs, which the chain did not do. Every live
/// lookup-table transaction diverged that way, cause `execution`, until the
/// replay refused it instead.
#[test]
fn test_a_lookup_table_the_replay_does_not_hold_refuses_execution() {
    let mut bundle = fixture("v0-lookup-table");
    let table = bundle
        .accounts
        .iter()
        .find(|a| a.owner == "AddressLookupTab1e1111111111111111111111111")
        .expect("the fixture carries its lookup table")
        .pubkey
        .clone();
    // Control: with the table, the same bundle replays to `match`.
    let (_, verdict) = run(&bundle);
    assert_eq!(verdict.status, Status::Match, "{:?}", verdict.facts);
    bundle.accounts.retain(|a| a.pubkey != table);
    let mut replay = Replay::new(&bundle).unwrap();
    match replay.execute(&bundle.transactions[0]).unwrap() {
        TxOutcome::NotExecuted(n) => {
            assert!(n.reason.starts_with("prestate-unavailable"), "{}", n.reason);
            assert!(n.reason.contains(&table), "{}", n.reason);
        }
        TxOutcome::Executed(_) => panic!("executed without the lookup table it reads"),
    }
}

#[test]
fn test_the_trace_follows_the_vm_and_its_cpis() {
    let bundle = fixture("ata-create-cpi");
    let (exec, _) = run(&bundle);
    let dir = tempfile::tempdir().unwrap();
    let mut replay = Replay::new(&bundle).unwrap();
    let TxOutcome::Executed(exec2) = replay.execute(&bundle.transactions[0]).unwrap() else {
        panic!()
    };
    let listings = exec2
        .instructions
        .iter()
        .filter_map(|r| r.listing)
        .filter_map(|k| replay.listing(k).map(|l| (k, l)))
        .collect();
    let written = codetracer_solana_recorder::onchain::ctfs::write_transaction_trace(
        &exec2,
        &listings,
        dir.path(),
        &codetracer_solana_recorder::onchain::ctfs::TraceOptions { registers: false },
    )
    .unwrap();
    // One step per SBF instruction the VM executed, one per builtin
    // invocation, and one for the transaction frame.
    let sbf: u64 = exec
        .instructions
        .iter()
        .filter_map(|r| r.registers.as_ref().map(|v| v.len() as u64))
        .sum();
    let builtins = exec
        .instructions
        .iter()
        .filter(|r| r.registers.is_none())
        .count() as u64;
    assert_eq!(written.steps, sbf + builtins + 1);
    let tree = std::fs::read_to_string(dir.path().join("transaction.txt")).unwrap();
    assert!(
        tree.contains("\n  [6] 11111111111111111111111111111111 (builtin)"),
        "{tree}"
    );
}

/// File offset of the instruction at an ELF64 image's entrypoint.
fn entrypoint_offset(elf: &[u8]) -> Option<usize> {
    let u16_at = |o: usize| u16::from_le_bytes(elf[o..o + 2].try_into().unwrap()) as usize;
    let u64_at = |o: usize| u64::from_le_bytes(elf[o..o + 8].try_into().unwrap()) as usize;
    let u32_at = |o: usize| u32::from_le_bytes(elf[o..o + 4].try_into().unwrap()) as usize;
    let shoff = u64_at(0x28);
    let shentsize = u16_at(0x3a);
    let shnum = u16_at(0x3c);
    let shstrndx = u16_at(0x3e);
    let strtab = u64_at(shoff + shstrndx * shentsize + 0x18);
    for i in 0..shnum {
        let sh = shoff + i * shentsize;
        let name = strtab + u32_at(sh);
        if elf[name..].starts_with(b".text\0") {
            let (addr, offset) = (u64_at(sh + 0x10), u64_at(sh + 0x18));
            return u64_at(0x18).checked_sub(addr).map(|d| offset + d);
        }
    }
    None
}

#[test]
fn test_a_refused_transaction_stops_the_replay_holding_what_it_writes() {
    use codetracer_solana_recorder::onchain::{Summary, ctfs::TraceOptions, replay_stream};
    let bundle = fixture("p-token-transfer");
    let (exec, _) = run(&bundle);
    let good = with_recorded_prefacts(&bundle, &exec.account_keys);
    let sender = exec.account_keys[1].clone();
    let tx = serde_json::to_value(&good.transactions[0]).unwrap();
    let mut tx_op = tx.clone();
    tx_op["op"] = "tx".into();

    let stream = |accounts: Vec<&codetracer_solana_recorder::onchain::bundle::AccountEntry>,
                  ops: &[serde_json::Value]|
     -> (Vec<serde_json::Value>, Summary) {
        let mut input = String::new();
        input +=
            &serde_json::json!({"op": "init", "sysvars": good.sysvars, "features": good.features})
                .to_string();
        input += "\n";
        input += &serde_json::json!({"op": "accounts", "accounts": accounts}).to_string();
        input += "\n";
        for op in ops {
            input += &op.to_string();
            input += "\n";
        }
        let dir = tempfile::tempdir().unwrap();
        let mut out = Vec::new();
        let s = replay_stream(
            input.as_bytes(),
            &mut out,
            dir.path(),
            &TraceOptions { registers: false },
        )
        .unwrap();
        let lines = String::from_utf8(out)
            .unwrap()
            .lines()
            .map(|l| serde_json::from_str(l).unwrap())
            .collect();
        (lines, s)
    };

    // Without the sender's token account the transaction is refused, and the
    // accounts it writes stop being held: supplying the missing one does not
    // make the transaction runnable, because its other writable accounts are
    // now unknown too.
    let without: Vec<_> = good
        .accounts
        .iter()
        .filter(|a| a.pubkey != sender)
        .collect();
    let only_sender: Vec<_> = good
        .accounts
        .iter()
        .filter(|a| a.pubkey == sender)
        .collect();
    let (lines, s) = stream(
        without,
        &[
            tx_op.clone(),
            serde_json::json!({"op": "accounts", "accounts": only_sender}),
            tx_op.clone(),
        ],
    );
    assert_eq!(lines[2]["executed"], false, "{}", lines[2]);
    assert!(lines[2]["evicted"].as_u64().unwrap() > 0, "{}", lines[2]);
    assert_eq!(lines[4]["executed"], false, "{}", lines[4]);
    assert_eq!(s.matched, 0);

    // Control: with every account held from the start, the same stream matches.
    let (lines, s) = stream(good.accounts.iter().collect(), &[tx_op]);
    assert_eq!(lines[2]["verdict"]["status"], "match", "{}", lines[2]);
    assert_eq!(s.matched, 1);
}

#[test]
fn test_a_trace_rebuilt_from_its_bundle_is_byte_identical() {
    use codetracer_solana_recorder::onchain::{ctfs::TraceOptions, replay_bundle};
    let bundle = fixture("ata-create-cpi");
    let (exec, _) = run(&bundle);
    let good = with_recorded_prefacts(&bundle, &exec.account_keys);
    let sig = good.transactions[0].signature.clone();
    let opts = TraceOptions { registers: true };

    let first = tempfile::tempdir().unwrap();
    let s = replay_bundle(&good, first.path(), &opts).unwrap();
    assert_eq!(s.matched, 1);
    let trace_dir = first.path().join("traces").join(&sig);
    let emitted: codetracer_solana_recorder::onchain::bundle::ReplayBundle =
        serde_json::from_slice(&std::fs::read(trace_dir.join("replay.bundle.json")).unwrap())
            .unwrap();

    // The emitted bundle holds only what this transaction needed, and is
    // enough on its own: replaying it gives the same verdict and the same bytes.
    assert!(emitted.accounts.len() <= good.accounts.len());
    let second = tempfile::tempdir().unwrap();
    let s2 = replay_bundle(&emitted, second.path(), &opts).unwrap();
    assert_eq!(s2.matched, 1);
    let ct = |dir: &std::path::Path| {
        std::fs::read(dir.join("traces").join(&sig).join(format!("{sig}.ct"))).unwrap()
    };
    assert_eq!(
        ct(first.path()),
        ct(second.path()),
        "the container bytes differ"
    );

    // Control: a different transaction's container differs, so equality above
    // is not two empty or constant files.
    let other = fixture("p-token-transfer");
    let (oexec, _) = run(&other);
    let third = tempfile::tempdir().unwrap();
    replay_bundle(
        &with_recorded_prefacts(&other, &oexec.account_keys),
        third.path(),
        &opts,
    )
    .unwrap();
    let osig = &other.transactions[0].signature;
    let other_ct = std::fs::read(
        third
            .path()
            .join("traces")
            .join(osig)
            .join(format!("{osig}.ct")),
    )
    .unwrap();
    assert_ne!(ct(first.path()), other_ct);
}

#[test]
fn test_an_sbf_invocation_without_its_register_trace_is_caught() {
    use codetracer_solana_recorder::onchain::untraced_sbf_invocations;
    let bundle = fixture("ata-create-cpi");
    let replay = Replay::new(&bundle).unwrap();
    let (mut exec, _) = run(&bundle);
    // Control: on the real execution every non-builtin invocation has its trace,
    // and the builtin System program legitimately has none.
    assert!(untraced_sbf_invocations(&exec, |p| replay.is_builtin(p)).is_empty());
    assert!(exec.instructions.iter().any(|r| r.registers.is_none()));
    // The defect: one SBF invocation (a CPI into SPL Token) loses its register trace,
    // which a trace writer would otherwise render as a one-step builtin frame.
    let victim = exec
        .instructions
        .iter()
        .position(|r| r.caller.is_some() && r.registers.is_some())
        .unwrap();
    exec.instructions[victim].registers = None;
    let named = untraced_sbf_invocations(&exec, |p| replay.is_builtin(p));
    assert_eq!(named, vec![exec.instructions[victim].program_id.clone()]);
}

// ---------------------------------------------------------------------------
// A bundle's `signature` field becomes part of the output path
// (`traces/<signature>/`), and a bundle is a file the recorder does not
// control. These cover both halves of the repair: the value is checked where
// the bundle is READ, so no later code holds an unchecked one, and the folders
// made below the output folder refuse an entry that is already there and is
// not a real directory.
//
// The two controls at the end exist because the strict creation could
// otherwise break a use that is supported today and had no test: replaying the
// same bundle twice into one output folder, which `verdicts.jsonl`'s truncating
// `File::create` shows is intended, and a bundle carrying one signature twice.
// ---------------------------------------------------------------------------

/// Read a fixture back through the real `read_bundle`, with its first
/// transaction's `signature` replaced. Returns the error chain as text so a
/// test can say which refusal it expected.
fn read_with_signature(name: &str, signature: &str) -> Result<ReplayBundle, String> {
    let dir = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/onchain");
    let text =
        std::fs::read_to_string(dir.join(format!("{name}.bundle.json"))).expect("fixture reads");
    let mut doc: serde_json::Value = serde_json::from_str(&text).expect("fixture parses");
    doc["transactions"][0]["signature"] = serde_json::Value::String(signature.to_string());
    let dest = tempfile::NamedTempFile::new().expect("temp file");
    std::fs::write(
        dest.path(),
        serde_json::to_vec(&doc).expect("re-serializes"),
    )
    .expect("temp file writes");
    read_bundle(dest.path()).map_err(|e| format!("{e:#}"))
}

#[test]
fn a_bundle_signature_that_climbs_out_of_the_output_folder_is_refused() {
    for bad in ["../..", "../../escaped", "..", "../sibling/escaped"] {
        let err = read_with_signature("p-token-transfer", bad)
            .expect_err("a traversing signature must not be accepted");
        assert!(
            err.contains("does not carry a usable signature"),
            "signature {bad:?} was refused, but not by the signature check: {err}"
        );
    }
}

#[test]
fn an_absolute_bundle_signature_is_refused() {
    for bad in ["/tmp/escaped", "/etc/cron.d/escaped"] {
        let err = read_with_signature("p-token-transfer", bad)
            .expect_err("an absolute signature must not be accepted");
        assert!(
            err.contains("does not carry a usable signature"),
            "signature {bad:?} was refused, but not by the signature check: {err}"
        );
    }
}

#[test]
fn a_bundle_signature_of_the_wrong_length_is_refused() {
    // Valid base-58 that is not a signature: 32 bytes, the width of a pubkey,
    // rather than a signature's 64. The alphabet rule cannot catch this one.
    let err = read_with_signature("p-token-transfer", "11111111111111111111111111111111")
        .expect_err("a 32-byte value must not pass as a signature");
    assert!(
        err.contains("decoded length is 32 bytes, expected 64"),
        "refused, but not for its length: {err}"
    );
}

#[test]
fn a_bundle_signature_outside_the_base58_alphabet_is_refused() {
    // The real signature with its first character replaced by `0`, which
    // base-58 excludes: same length, one character off the alphabet.
    let real =
        "5o9NiMoWj5w2EQVWNB42RyMxMjscoT4cEssYruwwc2GJKZ61oT8g8dGPizJEPodzY3jcRdLQPQXKRbmmVxyopy1u";
    let bad = format!("0{}", &real[1..]);
    let err = read_with_signature("p-token-transfer", &bad)
        .expect_err("a non-base58 value must not pass");
    assert!(
        err.contains("does not carry a usable signature"),
        "refused, but not by the signature check: {err}"
    );
}

#[test]
fn the_fixtures_own_signature_is_accepted() {
    // The positive control for the four refusals above: the check must not
    // refuse a real signature, or every test above would pass vacuously.
    let real =
        "5o9NiMoWj5w2EQVWNB42RyMxMjscoT4cEssYruwwc2GJKZ61oT8g8dGPizJEPodzY3jcRdLQPQXKRbmmVxyopy1u";
    let bundle = read_with_signature("p-token-transfer", real)
        .expect("a real signature must still be accepted");
    assert_eq!(bundle.transactions[0].signature, real);
}

#[test]
fn a_bundle_with_a_bad_signature_is_refused_before_anything_is_written() {
    use codetracer_solana_recorder::onchain::{ctfs::TraceOptions, replay_bundle_file};
    let dir = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/onchain");
    let text = std::fs::read_to_string(dir.join("p-token-transfer.bundle.json")).expect("reads");
    let mut doc: serde_json::Value = serde_json::from_str(&text).expect("parses");
    doc["transactions"][0]["signature"] = serde_json::Value::String("../../escaped".into());
    let bundle_file = tempfile::NamedTempFile::new().expect("temp file");
    std::fs::write(bundle_file.path(), serde_json::to_vec(&doc).unwrap()).expect("writes");

    let parent = tempfile::tempdir().expect("tempdir");
    let out = parent.path().join("out");
    let err = match replay_bundle_file(bundle_file.path(), &out, &TraceOptions { registers: false })
    {
        Ok(_) => panic!("the bundle must be refused"),
        Err(e) => e,
    };
    assert!(
        format!("{err:#}").contains("does not carry a usable signature"),
        "refused, but not by the signature check: {err:#}"
    );
    // The reader refuses before the driver runs, so the output folder is not
    // even brought into being.
    assert!(
        !out.exists(),
        "the output folder was created although the bundle was refused"
    );
}

#[cfg(unix)]
#[test]
fn a_link_planted_where_a_trace_folder_goes_is_refused() {
    use codetracer_solana_recorder::onchain::{ctfs::TraceOptions, replay_bundle};
    let bundle = fixture("p-token-transfer");
    let (exec, _) = run(&bundle);
    let good = with_recorded_prefacts(&bundle, &exec.account_keys);
    let sig = good.transactions[0].signature.clone();

    let out = tempfile::tempdir().expect("tempdir");
    let victim = tempfile::tempdir().expect("tempdir");
    std::fs::create_dir(out.path().join("traces")).expect("traces/ is made by hand here");
    std::os::unix::fs::symlink(victim.path(), out.path().join("traces").join(&sig))
        .expect("the link is planted");

    let err = match replay_bundle(&good, out.path(), &TraceOptions { registers: false }) {
        Ok(_) => panic!("a planted link must be refused"),
        Err(e) => e,
    };
    let err = format!("{err:#}");
    assert!(
        err.contains("refusing to write into") && err.contains(&sig),
        "refused, but not by the planted-entry rule, and the folder must be named: {err}"
    );
    assert_eq!(
        std::fs::read_dir(victim.path())
            .expect("victim reads")
            .count(),
        0,
        "the link was followed: something was written through it"
    );
}

#[test]
fn control_the_same_bundle_replayed_twice_into_one_folder_still_succeeds() {
    use codetracer_solana_recorder::onchain::{ctfs::TraceOptions, replay_bundle};
    let bundle = fixture("p-token-transfer");
    let (exec, _) = run(&bundle);
    let good = with_recorded_prefacts(&bundle, &exec.account_keys);
    let opts = TraceOptions { registers: false };

    let out = tempfile::tempdir().expect("tempdir");
    replay_bundle(&good, out.path(), &opts).expect("the first replay writes");
    // Supported today: verdicts.jsonl is truncated rather than refused, and the
    // README calls this the form a capture writes and CI pins. The strict
    // folder creation must reuse a real directory a previous run left.
    replay_bundle(&good, out.path(), &opts)
        .expect("replaying the same bundle into the same folder must still succeed");
}

#[test]
fn control_a_bundle_carrying_one_signature_twice_is_not_refused_by_the_folder_rule() {
    use codetracer_solana_recorder::onchain::{ctfs::TraceOptions, replay_bundle};
    let bundle = fixture("p-token-transfer");
    let (exec, _) = run(&bundle);
    let mut good = with_recorded_prefacts(&bundle, &exec.account_keys);
    let repeated = good.transactions[0].clone();
    good.transactions.push(repeated);

    let out = tempfile::tempdir().expect("tempdir");
    // Nothing dedupes signatures inside one bundle, so both transactions write
    // into one folder. Whether replaying a transaction twice succeeds on the
    // chain's own terms is not this test's business; what it holds is that the
    // folder rule is not what stops it.
    if let Err(e) = replay_bundle(&good, out.path(), &TraceOptions { registers: false }) {
        let e = format!("{e:#}");
        assert!(
            !e.contains("refusing to write into"),
            "the folder rule refused a repeated signature inside one bundle: {e}"
        );
    }
}
