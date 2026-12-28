//! Review faults in stripped-program recording (pull request #21).
//!
//! Each test records a program, decodes the `.ct` container, and compares
//! files, lines, calls and returns. A recording that was never written fails
//! the same assertions: there is no container to decode.

use std::path::{Path, PathBuf};
use std::process::Command;

use codetracer_solana_recorder::executor::execute_with_tracing;
use codetracer_solana_recorder::onchain::bundle::read_bundle;
use codetracer_solana_recorder::onchain::listing::{Flow, Listing};
use codetracer_solana_recorder::recorder::{record_from_snapshots, record_from_traces};
use codetracer_solana_recorder::register_trace::{RegisterSnapshot, parse_regs_file};
use codetracer_trace_types::{TraceLowLevelEvent, ValueRecord};

const TOKEN_SNAPSHOTS: usize = 27;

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

fn cargo_bin() -> Command {
    Command::new(env!("CARGO_BIN_EXE_codetracer-solana-recorder"))
}

fn snapshot_regs(pc: u64, r0: u64) -> RegisterSnapshot {
    let mut registers = [0u64; 12];
    registers[0] = r0;
    registers[11] = pc;
    RegisterSnapshot { registers }
}

struct Decoded {
    paths: Vec<PathBuf>,
    functions: Vec<String>,
    steps: Vec<Step>,
    calls: Vec<String>,
    returns: Vec<ValueRecord>,
    events: Vec<(String, String)>,
}

struct Step {
    path: PathBuf,
    line: i64,
    r0: Option<u64>,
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

fn decode_recording(out_dir: &Path) -> Decoded {
    let ct = std::fs::read_dir(out_dir)
        .unwrap_or_else(|e| panic!("read {}: {e}", out_dir.display()))
        .filter_map(|e| e.ok())
        .map(|e| e.path())
        .find(|p| p.extension().is_some_and(|ext| ext == "ct"))
        .unwrap_or_else(|| panic!("no .ct container in {}", out_dir.display()));
    let raw = codetracer_trace_reader::ctfs_reader::read_trace_from_ctfs(&ct)
        .unwrap_or_else(|e| panic!("decode {}: {e}", ct.display()));
    assert!(!raw.is_empty(), "{} decoded to no events", ct.display());

    let mut decoded = Decoded {
        paths: Vec::new(),
        functions: Vec::new(),
        steps: Vec::new(),
        calls: Vec::new(),
        returns: Vec::new(),
        events: Vec::new(),
    };
    let mut varnames: Vec<String> = Vec::new();
    for event in raw {
        match event {
            TraceLowLevelEvent::Path(p) => decoded.paths.push(p),
            TraceLowLevelEvent::Function(f) => decoded.functions.push(f.name),
            TraceLowLevelEvent::VariableName(n) | TraceLowLevelEvent::Variable(n) => {
                varnames.push(n);
            }
            TraceLowLevelEvent::Call(c) => {
                let name = decoded
                    .functions
                    .get(c.function_id.0)
                    .cloned()
                    .unwrap_or_else(|| format!("fn{}", c.function_id.0));
                decoded.calls.push(name);
            }
            TraceLowLevelEvent::Return(r) => {
                decoded.returns.push(r.return_value.clone());
            }
            TraceLowLevelEvent::Step(s) => {
                let path = decoded
                    .paths
                    .get(s.path_id.0)
                    .cloned()
                    .unwrap_or_else(|| PathBuf::from(format!("path{}", s.path_id.0)));
                decoded.steps.push(Step {
                    path,
                    line: s.line.0,
                    r0: None,
                });
            }
            TraceLowLevelEvent::Value(v) => {
                if let Some(step) = decoded.steps.last_mut() {
                    let name = varnames
                        .get(v.variable_id.0)
                        .map(String::as_str)
                        .unwrap_or("");
                    if name == "r0" {
                        step.r0 = unsigned_of(&v.value);
                    }
                }
            }
            TraceLowLevelEvent::Event(e) => {
                decoded.events.push((e.metadata, e.content));
            }
            _ => {}
        }
    }
    decoded
}

fn listing_files(dir: &Path) -> Vec<PathBuf> {
    std::fs::read_dir(dir)
        .unwrap_or_else(|e| panic!("read {}: {e}", dir.display()))
        .filter_map(|e| e.ok())
        .map(|e| e.path())
        .filter(|p| {
            p.file_name()
                .and_then(|n| n.to_str())
                .is_some_and(|n| n.contains(".listing") || n.ends_with(".sbf"))
        })
        .collect()
}

fn instruction_steps(decoded: &Decoded) -> Vec<&Step> {
    decoded.steps.iter().filter(|s| s.r0.is_some()).collect()
}

fn path_ends_with(path: &Path, suffix: &str) -> bool {
    path.to_string_lossy().replace('\\', "/").ends_with(suffix)
}

/// Internal calls and matching exits of `snapshots`, as the listing classifies
/// them. Syscalls stay in the current frame.
fn listing_calls_and_returns(listing: &Listing, snapshots: &[RegisterSnapshot]) -> (usize, usize) {
    let mut returns: Vec<usize> = Vec::new();
    let mut calls = 0usize;
    let mut exit_returns = 0usize;
    for (i, snap) in snapshots.iter().enumerate() {
        let pc = snap.pc() as usize;
        let next_pc = snapshots.get(i + 1).map(|s| s.pc() as usize);
        match listing.flow_of(pc) {
            Flow::Call { .. } => {
                if next_pc.is_some_and(|n| n != pc + 1) {
                    calls += 1;
                    returns.push(pc + 1);
                }
            }
            Flow::Exit => {
                if let (Some(&ret), Some(n)) = (returns.last(), next_pc) {
                    if n == ret {
                        returns.pop();
                        exit_returns += 1;
                    }
                }
            }
            Flow::Plain => {}
        }
    }
    (calls, exit_returns)
}

#[test]
fn listing_does_not_overwrite_a_stripped_sbf_program() {
    let tmp = tempfile::tempdir().unwrap();
    let program = tmp.path().join("foo.sbf");
    let elf = token_elf();
    std::fs::write(&program, &elf).expect("write stripped program");

    let output = cargo_bin()
        .args([
            "record",
            program.to_str().unwrap(),
            "--out-dir",
            tmp.path().to_str().unwrap(),
        ])
        .output()
        .expect("run recorder");
    assert!(
        output.status.success(),
        "recording foo.sbf into its own directory must succeed; stderr: {}",
        String::from_utf8_lossy(&output.stderr)
    );

    let after = std::fs::read(&program).expect("program file still readable");
    assert_eq!(
        after.len(),
        elf.len(),
        "the listing must not overwrite the program file {}",
        program.display()
    );
    assert_eq!(
        &after[..4.min(after.len())],
        b"\x7fELF",
        "the listing must not overwrite the program file {}",
        program.display()
    );
    assert_eq!(
        after,
        elf,
        "the listing must not overwrite the program file {}",
        program.display()
    );
    assert!(
        after.starts_with(b"\x7fELF"),
        "program file must still be the ELF after recording"
    );

    let listings: Vec<_> = listing_files(tmp.path())
        .into_iter()
        .filter(|p| p != &program)
        .collect();
    assert!(
        !listings.is_empty(),
        "recording must write a listing under a name that is not the program; dir: {:?}",
        std::fs::read_dir(tmp.path())
            .unwrap()
            .map(|e| e.unwrap().file_name())
            .collect::<Vec<_>>()
    );
    let listing_text = std::fs::read_to_string(&listings[0]).expect("listing is text");
    assert!(
        listing_text.contains("mov64") || listing_text.contains("exit"),
        "listing file should contain disassembled instructions, got: {}",
        listing_text.lines().take(5).collect::<Vec<_>>().join(" | ")
    );

    let decoded = decode_recording(tmp.path());
    let stepped = instruction_steps(&decoded);
    assert_eq!(
        stepped.len(),
        TOKEN_SNAPSHOTS,
        "stripped recording must contain one instruction step per snapshot; got {}",
        stepped.len()
    );
    assert!(
        stepped.iter().all(|s| {
            let name = s.path.file_name().and_then(|n| n.to_str()).unwrap_or("");
            name != "foo.sbf"
        }),
        "steps must point at the listing, not the program; steps: {:?}",
        stepped
            .iter()
            .map(|s| (s.path.display().to_string(), s.line))
            .collect::<Vec<_>>()
    );
    assert!(
        !decoded.calls.is_empty(),
        "recording must contain the entry call"
    );
    assert!(
        !decoded.returns.is_empty(),
        "recording must contain returns"
    );
}

#[test]
fn listing_refuses_to_write_over_an_input_file() {
    let tmp = tempfile::tempdir().unwrap();
    let elf = token_elf();
    let program = tmp.path().join("foo.so");
    std::fs::write(&program, &elf).unwrap();
    let regs = execute_with_tracing(&elf, 1_000_000).expect("token ELF executes");

    record_from_traces(&regs, &elf, &program, tmp.path()).expect("record stripped foo.so");
    let decoded = decode_recording(tmp.path());
    assert_eq!(
        instruction_steps(&decoded).len(),
        TOKEN_SNAPSHOTS,
        "the first recording must decode to every Token snapshot"
    );
    assert!(!decoded.calls.is_empty());
    assert!(!decoded.returns.is_empty());

    let listings: Vec<_> = listing_files(tmp.path())
        .into_iter()
        .filter(|p| p != &program)
        .collect();
    assert!(
        !listings.is_empty(),
        "a listing must be written beside the trace"
    );
    let listing_path = listings[0].clone();
    std::fs::remove_file(&listing_path).unwrap();
    if let Err(e) = std::fs::hard_link(&program, &listing_path) {
        // Creating a hard link is unavailable on some filesystems; the
        // overwrite check still ran in listing_does_not_overwrite_a_stripped_sbf_program.
        eprintln!("skipping hard-link refuse case: {e}");
        return;
    }

    let err = record_from_traces(&regs, &elf, &program, tmp.path())
        .expect_err("writing the listing over an input program must fail");
    let message = format!("{err:#}");
    assert!(
        message.to_lowercase().contains("input")
            || message.to_lowercase().contains("overwrite")
            || message.to_lowercase().contains("refus"),
        "refusal should say the listing would overwrite an input; got {message}"
    );
    let still = std::fs::read(&program).unwrap();
    assert_eq!(
        still.len(),
        elf.len(),
        "the input program must be left intact when the listing path is the same file"
    );
    assert_eq!(&still[..4], b"\x7fELF");
    let linked = std::fs::read(&listing_path).unwrap();
    assert_eq!(
        linked.len(),
        elf.len(),
        "the hard-linked input must be left intact"
    );
}

#[test]
fn stripped_deploy_copy_does_not_use_sibling_lib_rs_as_the_source_model() {
    let tmp = tempfile::tempdir().unwrap();
    let crate_root = tmp.path().join("token-crate");
    let deploy = crate_root.join("target").join("deploy");
    let src = crate_root.join("src");
    std::fs::create_dir_all(&deploy).unwrap();
    std::fs::create_dir_all(&src).unwrap();
    std::fs::write(
        crate_root.join("Cargo.toml"),
        "[package]\nname = \"token\"\n",
    )
    .unwrap();

    // Line 10 is the review's `panic!("unreached")`. The file is long enough
    // that every listing line of the Token program lands inside
    // `process_instruction`, so a lookup of any listing position in this file
    // synthesises a panic, names the Rust function, or both.
    let mut lib = String::from("fn process_instruction() {\n");
    for i in 2..=9 {
        lib.push_str(&format!("    let _x{i} = 1;\n"));
    }
    lib.push_str("    panic!(\"unreached\");\n");
    for _ in 11..=20_000 {
        lib.push_str("    panic!(\"unreached\");\n");
    }
    lib.push_str("    return Err(ProgramError::Custom(1));\n");
    lib.push_str("}\n");
    let lib_path = src.join("lib.rs");
    std::fs::write(&lib_path, &lib).unwrap();
    assert!(
        lib.lines().nth(9).is_some_and(|l| l.contains("panic!")),
        "fixture lib.rs line 10 must be the panic the review named"
    );

    let elf = token_elf();
    let program = deploy.join("foo.so");
    std::fs::write(&program, &elf).unwrap();

    let out = tmp.path().join("trace");
    let output = cargo_bin()
        .args([
            "record",
            program.to_str().unwrap(),
            "--out-dir",
            out.to_str().unwrap(),
        ])
        .output()
        .expect("run recorder");
    assert!(
        output.status.success(),
        "recording stripped target/deploy/foo.so must succeed; stderr: {}",
        String::from_utf8_lossy(&output.stderr)
    );

    let decoded = decode_recording(&out);
    let stepped = instruction_steps(&decoded);
    assert_eq!(
        stepped.len(),
        TOKEN_SNAPSHOTS,
        "every stripped instruction must be a step; got {} steps",
        stepped.len()
    );
    for (i, step) in stepped.iter().enumerate() {
        let path = step.path.to_string_lossy().replace('\\', "/");
        assert!(
            !path.ends_with("lib.rs"),
            "step {i} is at {path}:{}, a listing position looked up as the sibling Rust file",
            step.line
        );
        assert!(
            path.contains(".listing") || path.ends_with(".sbf"),
            "step {i} should be on the listing, got {path}:{}",
            step.line
        );
    }

    let listing = Listing::from_elf_bytes(&elf).expect("disassemble Token ELF");
    let regs = execute_with_tracing(&elf, 1_000_000).expect("execute Token ELF");
    let snapshots = parse_regs_file(&regs).expect("parse regs");
    assert_eq!(snapshots.len(), TOKEN_SNAPSHOTS);
    let listing_lines: Vec<i64> = snapshots
        .iter()
        .map(|s| listing.line_of(s.pc() as usize) as i64)
        .collect();
    let recorded_lines: Vec<i64> = stepped.iter().map(|s| s.line).collect();
    assert_eq!(
        recorded_lines, listing_lines,
        "listing steps must keep listing line numbers"
    );

    assert!(
        decoded
            .events
            .iter()
            .all(|(meta, content)| meta != "SolanaPanic" && !content.contains("unreached")),
        "a listing line must not synthesise lib.rs's panic; events: {:?}",
        decoded.events
    );
    assert!(
        decoded.calls.iter().all(|n| n != "process_instruction"),
        "function names must not come from lib.rs; calls: {:?}",
        decoded.calls
    );
    assert!(
        decoded
            .returns
            .iter()
            .all(|v| !matches!(v, ValueRecord::Variant { .. } | ValueRecord::Error { .. })),
        "return values must not be synthesised from lib.rs; returns: {:?}",
        decoded.returns
    );
    assert!(!decoded.calls.is_empty());
    assert!(!decoded.returns.is_empty());
}

#[test]
fn step_is_kept_when_only_the_file_changes_at_the_same_line() {
    let tmp = tempfile::tempdir().unwrap();
    let src = tmp.path().join("source.rs");
    let mut text = String::new();
    for i in 1..=12 {
        text.push_str(&format!("// line {i}\n"));
    }
    std::fs::write(&src, text).unwrap();
    let listing = tmp.path().join("foo.sbf");
    let mut listing_text = String::new();
    for i in 1..=12 {
        listing_text.push_str(&format!("      {i}  mov64 r0, {i}\n"));
    }
    std::fs::write(&listing, listing_text).unwrap();

    let snapshots = vec![
        snapshot_regs(0, 11),
        snapshot_regs(1, 22),
        snapshot_regs(2, 33),
    ];
    let source_locs: Vec<(u64, &str, u32)> = vec![
        (0, src.to_str().unwrap(), 9),
        (1, listing.to_str().unwrap(), 10),
        (2, src.to_str().unwrap(), 10),
    ];

    let out = tmp.path().join("trace");
    record_from_snapshots(&snapshots, &source_locs, &src, &out).expect("record mixed files");

    let decoded = decode_recording(&out);
    let body: Vec<&Step> = decoded
        .steps
        .iter()
        .filter(|s| s.line == 9 || s.line == 10)
        .collect();
    assert_eq!(
        body.len(),
        3,
        "source.rs:9, foo.sbf:10 and source.rs:10 must each be a step; got {:?}",
        decoded
            .steps
            .iter()
            .map(|s| (s.path.display().to_string(), s.line, s.r0))
            .collect::<Vec<_>>()
    );
    assert!(
        path_ends_with(&body[0].path, "source.rs") && body[0].line == 9,
        "first mixed step should be source.rs:9, got {}:{}",
        body[0].path.display(),
        body[0].line
    );
    assert!(
        path_ends_with(&body[1].path, "foo.sbf") && body[1].line == 10,
        "second mixed step should be foo.sbf:10, got {}:{}",
        body[1].path.display(),
        body[1].line
    );
    assert!(
        path_ends_with(&body[2].path, "source.rs") && body[2].line == 10,
        "third mixed step should be source.rs:10, got {}:{}",
        body[2].path.display(),
        body[2].line
    );
    assert_eq!(body[0].r0, Some(11), "source.rs:9 keeps its registers");
    assert_eq!(body[1].r0, Some(22), "foo.sbf:10 keeps its registers");
    assert_eq!(
        body[2].r0,
        Some(33),
        "source.rs:10 must keep its own registers, not leave them on the step before"
    );
    assert!(!decoded.calls.is_empty());
    assert!(!decoded.returns.is_empty());
}

#[test]
fn stripped_token_calls_and_returns_follow_the_listing() {
    let elf = token_elf();
    let listing = Listing::from_elf_bytes(&elf).expect("disassemble Token ELF");
    let regs = execute_with_tracing(&elf, 1_000_000).expect("execute Token ELF");
    let snapshots = parse_regs_file(&regs).expect("parse regs");
    assert_eq!(snapshots.len(), TOKEN_SNAPSHOTS);

    let pcs: Vec<u64> = snapshots.iter().map(|s| s.pc()).collect();
    let branch_227_to_344 = pcs.windows(2).any(|w| w[0] == 227 && w[1] == 344);
    assert!(
        branch_227_to_344,
        "the Token fixture is expected to take the branch from PC 227 to 344; pcs: {pcs:?}"
    );
    assert_eq!(
        listing.flow_of(227),
        &Flow::Plain,
        "PC 227 is a conditional branch, not a call"
    );

    let (internal_calls, exit_returns) = listing_calls_and_returns(&listing, &snapshots);

    let tmp = tempfile::tempdir().unwrap();
    record_from_traces(&regs, &elf, Path::new("token.so"), tmp.path())
        .expect("record the stripped Token program");

    let decoded = decode_recording(tmp.path());
    let stepped = instruction_steps(&decoded);
    assert_eq!(
        stepped.len(),
        TOKEN_SNAPSHOTS,
        "stripped Token recording must contain the instruction steps"
    );
    assert!(
        stepped
            .iter()
            .any(|s| path_ends_with(&s.path, ".sbf")
                || s.path.to_string_lossy().contains(".listing")),
        "steps must land on the listing; paths: {:?}",
        decoded.paths
    );

    assert!(
        decoded.calls.iter().all(|n| !n.starts_with("fn_at_pc_")),
        "a listing branch must not become a synthetic call; calls: {:?}",
        decoded.calls
    );
    assert!(
        !decoded.calls.iter().any(|n| n == "fn_at_pc_344"),
        "the branch from 227 to 344 must not be recorded as call fn_at_pc_344; calls: {:?}",
        decoded.calls
    );

    // `<toplevel>` is opened by `start`; then the entry frame; then one
    // frame per internal call the listing names.
    let named_calls: Vec<&str> = decoded
        .calls
        .iter()
        .map(String::as_str)
        .filter(|n| *n != "<toplevel>")
        .collect();
    assert_eq!(
        named_calls.len(),
        1 + internal_calls,
        "calls must be the entry frame plus listing calls, not every jump > 2; calls: {:?}",
        decoded.calls
    );
    // Matching listing exits, the entry return, and the toplevel return.
    assert_eq!(
        decoded.returns.len(),
        exit_returns + 2,
        "returns must follow listing exits, not backward branches; returns: {}",
        decoded.returns.len()
    );

    let recorded_lines: Vec<i64> = stepped.iter().map(|s| s.line).collect();
    let listing_lines: Vec<i64> = snapshots
        .iter()
        .map(|s| listing.line_of(s.pc() as usize) as i64)
        .collect();
    assert_eq!(recorded_lines, listing_lines);
}
