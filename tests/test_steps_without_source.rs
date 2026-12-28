//! Recordings that used to lose their content.
//!
//! * A program with no usable DWARF line table (every stripped `.so`) was
//!   recorded as a single step on line 1, with no registers, because each
//!   snapshot whose PC had no source location was skipped.
//! * VM registers are unsigned 64-bit values. Storing them as `i64` showed
//!   `u64::MAX` as `-1`.
//!
//! Both assertions decode the `.ct` container the recorder wrote.

use std::path::{Path, PathBuf};

use codetracer_solana_recorder::executor::execute_with_tracing;
use codetracer_solana_recorder::onchain::bundle::read_bundle;
use codetracer_solana_recorder::onchain::ctfs::{TraceOptions, write_transaction_trace};
use codetracer_solana_recorder::onchain::engine::{Replay, TxOutcome};
use codetracer_solana_recorder::recorder::{record_from_snapshots, record_from_traces};
use codetracer_solana_recorder::register_trace::{RegisterSnapshot, parse_regs_file};
use codetracer_trace_types::{TraceLowLevelEvent, ValueRecord};

const TOKEN_SNAPSHOTS: usize = 27;
const REGISTERS_PER_STEP: usize = 11; // r0..r10

fn token_elf() -> Vec<u8> {
    let path = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("tests/fixtures/onchain/p-token-transfer.bundle.json");
    let bundle = read_bundle(&path).expect("p-token-transfer bundle reads");
    let programdata = bundle
        .accounts
        .iter()
        .find(|a| a.owner == "BPFLoaderUpgradeab1e11111111111111111111111" && !a.executable)
        .expect("the SPL Token programdata account");
    let data = programdata.data_bytes().expect("programdata is base64");
    data[45..].to_vec()
}

fn read_recorded_events(out_dir: &Path) -> Vec<TraceLowLevelEvent> {
    let ct = std::fs::read_dir(out_dir)
        .unwrap_or_else(|e| panic!("read {}: {e}", out_dir.display()))
        .filter_map(|e| e.ok())
        .map(|e| e.path())
        .find(|p| p.extension().is_some_and(|ext| ext == "ct"))
        .unwrap_or_else(|| panic!("no .ct container in {}", out_dir.display()));
    let events = codetracer_trace_reader::ctfs_reader::read_trace_from_ctfs(&ct)
        .unwrap_or_else(|e| panic!("decode {}: {e}", ct.display()));
    assert!(!events.is_empty(), "{} decoded to no events", ct.display());
    events
}

fn unsigned_of(value: &ValueRecord) -> Option<u64> {
    match value {
        ValueRecord::Int { i, .. } if *i >= 0 => Some(*i as u64),
        ValueRecord::BigInt {
            b, negative: false, ..
        } => {
            let mut bytes = [0u8; 8];
            let start = 8usize.saturating_sub(b.len());
            bytes[start..].copy_from_slice(&b[b.len().saturating_sub(8)..]);
            Some(u64::from_be_bytes(bytes))
        }
        _ => None,
    }
}

/// Steps that carry the VM registers r0..r10, in order.
fn steps_with_registers(events: &[TraceLowLevelEvent]) -> Vec<Vec<(String, u64)>> {
    let mut varnames: Vec<String> = Vec::new();
    let mut steps: Vec<Vec<(String, u64)>> = Vec::new();
    let mut current: Option<Vec<(String, u64)>> = None;
    for event in events {
        match event {
            TraceLowLevelEvent::VariableName(n) | TraceLowLevelEvent::Variable(n) => {
                varnames.push(n.clone());
            }
            TraceLowLevelEvent::Step(_) => {
                if let Some(vars) = current.take() {
                    steps.push(vars);
                }
                current = Some(Vec::new());
            }
            TraceLowLevelEvent::Value(v) => {
                if let Some(vars) = current.as_mut() {
                    let name = varnames
                        .get(v.variable_id.0)
                        .cloned()
                        .unwrap_or_else(|| format!("var{}", v.variable_id.0));
                    if let Some(u) = unsigned_of(&v.value) {
                        vars.push((name, u));
                    } else if name.starts_with('r') {
                        panic!(
                            "register {name} decoded as {:?}, which is not an unsigned value",
                            v.value
                        );
                    }
                }
            }
            _ => {}
        }
    }
    if let Some(vars) = current {
        steps.push(vars);
    }
    steps
        .into_iter()
        .filter(|vars| {
            vars.iter().filter(|(n, _)| n.starts_with('r')).count() >= REGISTERS_PER_STEP
        })
        .collect()
}

fn snapshot_regs(pc: u64, r0: u64) -> RegisterSnapshot {
    let mut registers = [0u64; 12];
    registers[0] = r0;
    registers[11] = pc;
    RegisterSnapshot { registers }
}

#[test]
fn stripped_token_program_records_every_snapshot_with_registers() {
    let elf = token_elf();
    let regs = execute_with_tracing(&elf, 1_000_000).expect("token ELF executes");
    let snapshots = parse_regs_file(&regs).expect("register trace parses");
    assert_eq!(
        snapshots.len(),
        TOKEN_SNAPSHOTS,
        "the Token program from p-token-transfer.bundle.json is expected to produce {TOKEN_SNAPSHOTS} snapshots"
    );

    let tmp = tempfile::tempdir().unwrap();
    record_from_traces(&regs, &elf, Path::new("token.so"), tmp.path())
        .expect("record the stripped Token program");

    let events = read_recorded_events(tmp.path());
    let stepped = steps_with_registers(&events);
    assert_eq!(
        stepped.len(),
        TOKEN_SNAPSHOTS,
        "every executed instruction of the stripped Token program must be a step with r0..r10; \
         got {} such steps (total Step events: {})",
        stepped.len(),
        events
            .iter()
            .filter(|e| matches!(e, TraceLowLevelEvent::Step(_)))
            .count()
    );
    for (i, vars) in stepped.iter().enumerate() {
        let names: Vec<&str> = vars.iter().map(|(n, _)| n.as_str()).collect();
        for r in 0..REGISTERS_PER_STEP {
            let want = format!("r{r}");
            assert!(
                names.contains(&want.as_str()),
                "step {i} is missing register {want}; vars: {names:?}"
            );
        }
        for r in 0..REGISTERS_PER_STEP {
            let recorded = vars
                .iter()
                .find(|(n, _)| n == &format!("r{r}"))
                .map(|(_, v)| *v)
                .unwrap();
            assert_eq!(
                recorded, snapshots[i].registers[r],
                "step {i} register r{r} should be the VM value"
            );
        }
    }
}

#[test]
fn unsigned_register_values_survive_the_recording() {
    // 2^63 - 1 fits in i64; 2^63 and 2^64 - 1 do not, and used to wrap.
    let values = [i64::MAX as u64, 1u64 << 63, u64::MAX];
    let snapshots: Vec<RegisterSnapshot> = values
        .iter()
        .enumerate()
        .map(|(i, &v)| snapshot_regs(i as u64, v))
        .collect();
    let locations: Vec<(u64, &str, u32)> = (0..values.len())
        .map(|i| (i as u64, "regs.rs", (i as u32) + 1))
        .collect();

    let tmp = tempfile::tempdir().unwrap();
    record_from_snapshots(&snapshots, &locations, Path::new("regs.rs"), tmp.path())
        .expect("record synthetic snapshots");

    let events = read_recorded_events(tmp.path());
    let stepped = steps_with_registers(&events);
    assert_eq!(
        stepped.len(),
        values.len(),
        "each synthetic snapshot should be a step with registers; got {}",
        stepped.len()
    );
    for (i, &want) in values.iter().enumerate() {
        let got = stepped[i]
            .iter()
            .find(|(n, _)| n == "r0")
            .map(|(_, v)| *v)
            .unwrap_or_else(|| panic!("step {i} has no r0"));
        assert_eq!(
            got, want,
            "r0 at step {i} should decode as the unsigned value {want}, got {got}"
        );
    }
}

#[test]
fn stripped_recording_keeps_unsigned_register_values() {
    let elf = token_elf();
    let mut regs = execute_with_tracing(&elf, 1_000_000).expect("token ELF executes");
    let values = [i64::MAX as u64, 1u64 << 63, u64::MAX];
    for (i, &v) in values.iter().enumerate() {
        let off = i * 96; // r0 is the first u64 of the row
        regs[off..off + 8].copy_from_slice(&v.to_le_bytes());
    }

    let tmp = tempfile::tempdir().unwrap();
    record_from_traces(&regs, &elf, Path::new("token.so"), tmp.path())
        .expect("record the stripped Token program");

    let events = read_recorded_events(tmp.path());
    let stepped = steps_with_registers(&events);
    assert!(
        stepped.len() >= values.len(),
        "stripped recording should contain the mutated snapshots; got {} steps with registers",
        stepped.len()
    );
    for (i, &want) in values.iter().enumerate() {
        let got = stepped[i]
            .iter()
            .find(|(n, _)| n == "r0")
            .map(|(_, v)| *v)
            .unwrap_or_else(|| panic!("stripped step {i} has no r0"));
        assert_eq!(got, want, "stripped recording r0 at step {i}");
    }
}

#[test]
fn onchain_trace_keeps_unsigned_register_values() {
    let path = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("tests/fixtures/onchain/p-token-transfer.bundle.json");
    let bundle = read_bundle(&path).expect("bundle reads");
    let mut replay = Replay::new(&bundle).expect("replay builds");
    let TxOutcome::Executed(mut exec) = replay
        .execute(&bundle.transactions[0])
        .expect("replay executes")
    else {
        panic!("p-token-transfer should execute");
    };

    let values = [i64::MAX as u64, 1u64 << 63, u64::MAX];
    let regs = exec
        .instructions
        .iter_mut()
        .find_map(|r| r.registers.as_mut())
        .expect("an SBF invocation carries a register trace");
    assert!(
        regs.len() >= values.len(),
        "need at least {} SBF instructions to place the boundary values",
        values.len()
    );
    for (i, &v) in values.iter().enumerate() {
        regs[i][0] = v;
    }

    let listings = exec
        .instructions
        .iter()
        .filter_map(|r| r.listing)
        .filter_map(|k| replay.listing(k).map(|l| (k, l)))
        .collect();
    let tmp = tempfile::tempdir().unwrap();
    write_transaction_trace(
        &exec,
        &listings,
        tmp.path(),
        &TraceOptions { registers: true },
    )
    .expect("write on-chain trace");

    let events = read_recorded_events(tmp.path());
    let stepped = steps_with_registers(&events);
    // The first stepped instruction with registers is the first SBF step
    // of the Token invocation (after the transaction / instruction frames).
    let token_steps: Vec<_> = stepped
        .iter()
        .filter(|vars| vars.iter().any(|(n, _)| n == "r0"))
        .collect();
    assert!(
        token_steps.len() >= values.len(),
        "on-chain trace should carry Token registers; got {} steps with r0",
        token_steps.len()
    );
    for (i, &want) in values.iter().enumerate() {
        let got = token_steps[i]
            .iter()
            .find(|(n, _)| n == "r0")
            .map(|(_, v)| *v)
            .unwrap();
        assert_eq!(got, want, "on-chain r0 at SBF step {i}");
    }
}
