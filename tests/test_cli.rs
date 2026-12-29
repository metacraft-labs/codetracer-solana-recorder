//! CLI-surface integration tests for `codetracer-solana-recorder`.
//!
//! Tests cover three areas:
//!
//! 1. **Smoke tests** — basic `--help`, `--version`, error paths.
//! 2. **`ct print` content** — record a fixture and pipe the resulting
//!    `.ct` container through `ct-print --json` from
//!    `codetracer-trace-format-nim` to make content-level assertions.
//!    Skips gracefully when `ct-print` is not present (i.e. when this
//!    crate is built outside the metacraft workspace).
//! 3. **CLI env-var contract** — exercise the post-2026-05-08
//!    `CODETRACER_SOLANA_RECORDER_OUT_DIR` /
//!    `CODETRACER_SOLANA_RECORDER_DISABLED` env vars and the
//!    no-`--format` invariant from `Recorder-CLI-Conventions.md` §4 / §5.
//!
//! History note: pre-2026-05-08 the recorder shipped a `--format
//! ctfs|binary|json` flag at two subcommand levels (`record`,
//! `replay`).  When the convention switched to CTFS-only the
//! `--format` argument was removed at every level and the dedicated
//! tests asserting on the OLD `--format` contract were
//! deleted/replaced.  See `AUDIT-CTFS-2026-05.md` ("Convention
//! compliance follow-up — 2026-05-08") for the full record.

use std::path::{Path, PathBuf};
use std::process::Command;

use codetracer_solana_recorder::recorder::record_from_snapshots;
use codetracer_solana_recorder::register_trace::{RegisterSnapshot, parse_regs_file};

fn cargo_bin() -> Command {
    Command::new(env!("CARGO_BIN_EXE_codetracer-solana-recorder"))
}

/// Path to the `ct-print` binary shipped with `codetracer-trace-format-nim`.
///
/// The Solana recorder is CTFS-only; tests that need to make
/// content-level assertions on a recorded trace pipe the `.ct`
/// container through `ct-print --json` and assert on the resulting
/// JSON.  This is the same workflow that `Recorder-CLI-Conventions.md`
/// §4 prescribes for downstream tools / golden snapshots.
fn ct_print_path() -> PathBuf {
    // `EXE_SUFFIX` is "" on Unix and ".exe" on Windows -- the Nim build
    // emits `ct-print.exe` there, so an extensionless path would fail the
    // `.exists()` checks even though `Command::new` would still resolve it.
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("..")
        .join("codetracer-trace-format-nim")
        .join(format!("ct-print{}", std::env::consts::EXE_SUFFIX))
}

/// Build a synthetic `.regs` binary blob simulating a 7-instruction program.
///
/// Mirrors `create_synthetic_regs` in `tests/test_tracer.rs` but stays
/// local so the CLI tests do not depend on cross-test helpers.
fn build_synthetic_regs() -> Vec<u8> {
    let mut data = Vec::new();
    for step in 0..7u64 {
        let mut regs = [0u64; 12];
        regs[11] = step; // PC
        match step {
            0 => {
                regs[1] = 10;
            }
            1 => {
                regs[1] = 10;
                regs[2] = 32;
            }
            2 => {
                regs[1] = 10;
                regs[2] = 32;
                regs[3] = 42;
            }
            3 => {
                regs[1] = 10;
                regs[2] = 32;
                regs[3] = 42;
                regs[4] = 84;
            }
            4 => {
                regs[1] = 10;
                regs[2] = 32;
                regs[3] = 42;
                regs[4] = 84;
                regs[5] = 94;
            }
            5 => {
                regs[0] = 94;
                regs[1] = 10;
                regs[2] = 32;
                regs[3] = 42;
                regs[4] = 84;
                regs[5] = 94;
            }
            6 => {
                regs[0] = 94;
                regs[1] = 10;
                regs[2] = 32;
                regs[3] = 42;
                regs[4] = 84;
                regs[5] = 94;
            }
            _ => {}
        }
        for r in &regs {
            data.extend_from_slice(&r.to_le_bytes());
        }
    }
    data
}

/// Write a minimal, structurally-valid SBF ELF64 file to `path`.
///
/// The recorder's `record` subcommand gates its input on the `\x7fELF`
/// magic bytes and then parses the file as an object via the `object`
/// crate.  Tests that exercise the CLI's `--regs` path (where the ELF is
/// used only for optional DWARF resolution) need *some* file that clears
/// both checks but does not depend on a built SBF program.
///
/// Previously these tests passed the recorder's own executable as the
/// stand-in ELF — which only works on platforms where that executable is
/// itself ELF-formatted (Linux).  On Windows the recorder binary is a PE,
/// so the `\x7fELF` gate rejected it.  This helper instead emits a real
/// 64-byte ELF64 header (little-endian, `e_machine = EM_BPF`) with no
/// sections or segments: `object::File::parse` accepts a header-only ELF,
/// and the recorder's `.text`/DWARF lookups fall back to their absent
/// defaults — exactly the "DWARF may not resolve, that is fine" contract
/// the `--regs` path already documents.
fn write_minimal_sbf_elf(path: &Path) {
    let mut elf = [0u8; 64];
    // e_ident
    elf[0..4].copy_from_slice(b"\x7fELF");
    elf[4] = 2; // EI_CLASS = ELFCLASS64
    elf[5] = 1; // EI_DATA  = ELFDATA2LSB (little-endian)
    elf[6] = 1; // EI_VERSION = EV_CURRENT
    // e_type = ET_DYN (2) — SBF programs are shared objects
    elf[16..18].copy_from_slice(&2u16.to_le_bytes());
    // e_machine = EM_BPF (247)
    elf[18..20].copy_from_slice(&247u16.to_le_bytes());
    // e_version = EV_CURRENT (1)
    elf[20..24].copy_from_slice(&1u32.to_le_bytes());
    // e_ehsize = 64
    elf[52..54].copy_from_slice(&64u16.to_le_bytes());
    // e_phentsize / e_shentsize left as 0 with zero counts — a valid
    // header-only ELF that `object` parses without sections/segments.
    std::fs::write(path, elf).expect("write minimal SBF ELF fixture");
}

/// Source locations matching the synthetic 7-step program (file `solana_fixture.rs`).
fn synthetic_source_locations() -> Vec<(u64, &'static str, u32)> {
    vec![
        (0, "solana_fixture.rs", 5),
        (1, "solana_fixture.rs", 6),
        (2, "solana_fixture.rs", 7),
        (3, "solana_fixture.rs", 8),
        (4, "solana_fixture.rs", 9),
        (5, "solana_fixture.rs", 10),
        (6, "solana_fixture.rs", 11),
    ]
}

// ===========================================================================
// Smoke tests
// ===========================================================================

#[test]
fn help_succeeds_and_mentions_name() {
    let output = cargo_bin().arg("--help").output().expect("failed to run");
    assert!(output.status.success());
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert!(
        stdout.contains("codetracer-solana-recorder"),
        "Help output should mention codetracer-solana-recorder, got: {stdout}"
    );
}

#[test]
fn version_succeeds_and_contains_version() {
    let output = cargo_bin()
        .arg("--version")
        .output()
        .expect("failed to run");
    assert!(output.status.success());
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert!(
        stdout.contains("0.1.0"),
        "Version output should contain 0.1.0, got: {stdout}"
    );
}

#[test]
fn record_nonexistent_file_fails() {
    let output = cargo_bin()
        .args(["record", "/nonexistent/path/program.so"])
        .output()
        .expect("failed to run");
    assert!(
        !output.status.success(),
        "record with nonexistent file should fail"
    );
}

#[test]
fn record_rejects_invalid_elf() {
    let tmp = tempfile::TempDir::new().expect("failed to create temp dir");
    let elf_file = tmp.path().join("dummy_program.so");
    std::fs::write(&elf_file, b"dummy ELF data").expect("failed to write dummy file");

    let out_dir = tmp.path().join("ct-traces");

    let output = cargo_bin()
        .args([
            "record",
            "-o",
            out_dir.to_str().unwrap(),
            elf_file.to_str().unwrap(),
        ])
        .output()
        .expect("failed to run");

    assert!(
        !output.status.success(),
        "record should fail for invalid ELF input"
    );

    let stderr = String::from_utf8_lossy(&output.stderr);
    // The error should specifically mention the ELF magic number validation.
    assert!(
        stderr.contains("ELF magic")
            || stderr.contains("invalid ELF")
            || stderr.contains("\\x7fELF"),
        "error should mention ELF magic number validation, got: {stderr}"
    );
}

/// Verify that a file with only the ELF magic but no valid structure is also rejected.
#[test]
fn record_rejects_elf_magic_only() {
    let tmp = tempfile::TempDir::new().expect("failed to create temp dir");
    let elf_file = tmp.path().join("magic_only.so");
    // Only the ELF magic bytes, nothing else.
    std::fs::write(&elf_file, b"\x7fELF").expect("failed to write file");

    let out_dir = tmp.path().join("ct-traces");

    let output = cargo_bin()
        .args([
            "record",
            "-o",
            out_dir.to_str().unwrap(),
            elf_file.to_str().unwrap(),
        ])
        .output()
        .expect("failed to run");

    assert!(
        !output.status.success(),
        "record should fail for a file that is only the ELF magic; stderr: {}",
        String::from_utf8_lossy(&output.stderr)
    );
}

/// Verify that the record subcommand with --regs but nonexistent regs file fails.
#[test]
fn record_rejects_missing_regs_file() {
    let tmp = tempfile::TempDir::new().expect("failed to create temp dir");
    // Create a valid ELF file (just magic + padding).
    let elf_file = tmp.path().join("valid.so");
    {
        use std::io::Write;
        let mut f = std::fs::File::create(&elf_file).unwrap();
        f.write_all(b"\x7fELF").unwrap();
        // Pad to a valid-ish ELF header size.
        f.write_all(&[0u8; 60]).unwrap();
    }

    let out_dir = tmp.path().join("ct-traces");

    let output = cargo_bin()
        .args([
            "record",
            "--regs",
            "/nonexistent/trace.regs",
            "-o",
            out_dir.to_str().unwrap(),
            elf_file.to_str().unwrap(),
        ])
        .output()
        .expect("failed to run");

    assert!(
        !output.status.success(),
        "record should fail when --regs file does not exist"
    );
}

// ===========================================================================
// CTFS content via `ct-print` — replaces the legacy `--format json` content
// assertions
// ===========================================================================

/// Record a synthetic 7-instruction program through `record_from_snapshots`,
/// then convert the produced `.ct` container to JSON via `ct-print` and
/// assert on:
///
/// 1. **Structural anchors** (legacy layer): `ct-print --json` output
///    contains the source filename and at least one of the SBF
///    register names somewhere in the textual rendering.
/// 2. **Exact decoded values** (the layer enabled by `ct-print --full`):
///    the synthetic fixture mirrors the canonical `(10 + 32) * 2 + 10
///    = 94` flow used by every other recorder's content test
///    (cairo / cardano / circom / flow / fuel / leo / miden / move /
///    polkavm).  Intermediate let-bindings `a=10`, `b=32`,
///    `sum_val=42`, `doubled=84`, `final_result=94` are not recovered
///    by the Solana recorder yet (no DWARF-aware let-binding pass —
///    same limitation as polkavm), so the canonical values surface
///    through the SBF register stream the synthetic snapshots seed:
///    `r1=10` (a), `r2=32` (b), `r3=42` (sum_val), `r4=84` (doubled),
///    `r5=94` (final_result), and `r0=94` for the return value.
///    Each value must surface in the trace as a step variable with a
///    decoded `Int` ValueRecord whose `i` field matches the canonical
///    literal.
///
/// Pre-2026-05-08 the recorder shipped a `--format json` mode and a
/// `trace.json` file was written directly.  The convention now mandates
/// CTFS-only output; `ct print` is the canonical conversion tool.  See
/// `Recorder-CLI-Conventions.md` §4.  `ct-print --full` (added 2026-05
/// in `codetracer-trace-format-nim`) is what enables the exact-value
/// layer — its output is a deterministic JSON document with every CBOR
/// `ValueRecord` decoded to a structured form like
/// `{"kind":"Int","i":42,"type_id":N}`.
///
/// The note in earlier revisions of this test about register integer
/// payloads not round-tripping through `ct-print --json` is empirically
/// obsolete for `--full`: the recorder's
/// `register_variable_with_full_value` path decodes back to
/// `{"kind":"Int","i":<n>,"type_id":N}` with values intact.  The
/// strict `value.kind == "Int"` invariant means: if a future Solana
/// recorder upgrade emits a different `ValueRecord` variant for SBF
/// register values (e.g. a `Raw` 8-byte register snapshot once the
/// recorder learns to surface 64-bit unsigned values that overflow
/// i64), this test fails loudly and the next maintainer extends the
/// assertion to the new variant rather than silently accepting it.
#[test]
fn test_recorded_trace_via_ct_print_json() {
    let ct_print = ct_print_path();
    if !ct_print.exists() {
        eprintln!(
            "SKIP: ct-print not found at {} — only available within the \
             metacraft workspace where codetracer-trace-format-nim is a sibling.",
            ct_print.display()
        );
        return;
    }

    let tmp_dir = tempfile::tempdir().expect("failed to create temp dir");
    let out_dir = tmp_dir.path().join("traces");
    std::fs::create_dir_all(&out_dir).unwrap();

    let regs_data = build_synthetic_regs();
    let snapshots: Vec<RegisterSnapshot> = parse_regs_file(&regs_data).unwrap();
    let source_locs = synthetic_source_locations();

    record_from_snapshots(
        &snapshots,
        &source_locs,
        Path::new("solana_fixture.rs"),
        &out_dir,
    )
    .expect("recorder should succeed on the synthetic fixture");

    let ct_files: Vec<_> = std::fs::read_dir(&out_dir)
        .expect("failed to read output directory")
        .filter_map(|e| e.ok())
        .map(|e| e.path())
        .filter(|p| p.extension().is_some_and(|ext| ext == "ct"))
        .collect();
    assert!(
        !ct_files.is_empty(),
        "expected at least one .ct file in {}",
        out_dir.display()
    );
    let ct_path = &ct_files[0];

    // -----------------------------------------------------------------
    // Layer 1 (legacy): ct-print --json — substring presence checks.
    // Kept as a safety net so a regression in the textual rendering
    // is caught even if --full's JSON shape evolves.
    // -----------------------------------------------------------------
    let output = Command::new(&ct_print)
        .args(["--json"])
        .arg(ct_path)
        .output()
        .expect("failed to run ct-print");

    assert!(
        output.status.success(),
        "ct-print --json should succeed; stderr: {}",
        String::from_utf8_lossy(&output.stderr)
    );

    let stdout_json = String::from_utf8_lossy(&output.stdout);
    assert!(
        !stdout_json.is_empty(),
        "ct-print --json produced empty output"
    );

    // Structural anchor 1: the fixture source path name appears in the
    // path stream rendered by ct-print.
    assert!(
        stdout_json.contains("solana_fixture.rs"),
        "ct-print --json output should mention the fixture source path \
         (solana_fixture.rs); got:\n{stdout_json}"
    );

    // Structural anchor 2: at least one of the SBF register names
    // captured by the tracer (r0..r10) appears.  The recorder emits
    // these as variable names per step — see
    // `record_from_snapshots_into_writer` in `src/recorder.rs`.
    let register_anchor = ["r0", "r1", "r2", "r3", "r4", "r5"]
        .iter()
        .any(|v| stdout_json.contains(v));
    assert!(
        register_anchor,
        "ct-print --json output should mention at least one of the \
         SBF register names (r0..r5); got:\n{stdout_json}"
    );

    // -----------------------------------------------------------------
    // Layer 2 (the upgrade): ct-print --full — exact decoded values.
    // -----------------------------------------------------------------
    let full_output = Command::new(&ct_print)
        .args(["--full", "--strip-paths"])
        .arg(ct_path)
        .output()
        .expect("failed to run ct-print --full");

    assert!(
        full_output.status.success(),
        "ct-print --full should succeed; stderr: {}",
        String::from_utf8_lossy(&full_output.stderr)
    );

    let doc: serde_json::Value = serde_json::from_slice(&full_output.stdout)
        .expect("ct-print --full should emit valid JSON");

    // ----- Path table: the canonical fixture path must appear ---------
    let paths: Vec<&str> = doc["paths"]
        .as_array()
        .expect("paths array")
        .iter()
        .filter_map(|v| v.as_str())
        .collect();
    assert!(
        paths.iter().any(|p| p.ends_with("solana_fixture.rs")),
        "expected solana_fixture.rs in paths table; got {:?}",
        paths
    );

    // ----- Function table: exactly `main` ----------------------------
    // The Solana recorder synthesises a single top-level `main`
    // function for every recording (see
    // `record_from_snapshots_into_writer` in `src/recorder.rs`) and
    // emits no nested call frames for the synthetic fixture (the PC
    // jumps stay within the +/- 2 step delta that the recorder's call
    // heuristic tolerates without synthesising an `fn_at_pc_*`
    // frame).  Pin both invariants down explicitly so a future change
    // (DWARF-aware function-name resolution, or a different call
    // heuristic) trips this assertion and the next maintainer extends
    // the call-sequence checks below to cover the new behaviour.
    let functions: Vec<&str> = doc["functions"]
        .as_array()
        .expect("functions array")
        .iter()
        .filter_map(|v| v.as_str())
        .collect();
    // TWO: `<toplevel>` plus the program's own entry point. `<toplevel>` is
    // the call tree's root, registered by `start` — see `trace-events.md`
    // §"Recorder Integration — Starting a Recording" — so every recording
    // carries it as function 0.
    assert_eq!(
        functions.len(),
        2,
        "expected exactly 2 entries in the functions table (`<toplevel>` and \
         the entry point); got {:?} — \
         if multi-frame call synthesis or DWARF function-name \
         resolution has landed, extend this test to assert on the \
         resolved names via `ends_with` matching",
        functions
    );
    assert_eq!(
        functions[0], "<toplevel>",
        "the call tree's root is function 0; got {:?}",
        functions
    );
    assert!(
        functions[1].ends_with("main"),
        "expected the program's own entry point after `<toplevel>`; got {:?}",
        functions
    );

    // ----- Step / call counts ----------------------------------------
    // The recorder emits one initial step at the trace start (line 1),
    // then a delta step per source-line transition for each of the 7
    // synthetic snapshots (lines 5..=11), for 8 step events total.  A
    // single call_entry frame for `main` wraps the whole trace.  These
    // are stable properties of the synthetic fixture under the current
    // Solana recorder — if they change, that's a real regression to
    // investigate, not a flake.
    let counts = &doc["counts"];
    assert_eq!(
        counts["steps"].as_u64(),
        Some(8),
        "expected 8 step events for the synthetic Solana fixture; \
         counts={counts}",
    );
    // TWO: the `<toplevel>` frame `start` opens as the call tree's root
    // (`trace-events.md` §"Recorder Integration — Starting a Recording") and
    // the synthesised `main` frame inside it. The step count is unchanged —
    // the entry step was always emitted.
    assert_eq!(
        counts["calls"].as_u64(),
        Some(2),
        "expected 2 call events (`<toplevel>` and the synthesised `main` \
         frame); counts={counts}",
    );
    assert_eq!(
        counts["paths"].as_u64(),
        Some(1),
        "expected exactly 1 path (solana_fixture.rs); counts={counts}",
    );

    let events = doc["events"].as_array().expect("events array");

    // ----- Call sequence: `<toplevel>`, then `main` -------------------
    // `<toplevel>` is the call tree's root, opened by `start`
    // (`trace-events.md` §"Recorder Integration — Starting a Recording"), and
    // `main` is the frame the recorder synthesises inside it.
    let call_sequence: Vec<&str> = events
        .iter()
        .filter(|e| e["kind"] == "call_entry")
        .filter_map(|e| e["function"].as_str())
        .collect();
    assert_eq!(
        call_sequence.len(),
        2,
        "expected 2 call_entry events (`<toplevel>` then `main`); got {:?}",
        call_sequence
    );
    assert_eq!(
        call_sequence[0], "<toplevel>",
        "the first call_entry is the call tree's root; got {:?}",
        call_sequence
    );
    assert!(
        call_sequence[1].ends_with("main"),
        "expected `main` inside `<toplevel>`; got {:?}",
        call_sequence
    );

    // ----- Strict ValueRecord variant + exact decoded values ---------
    // Collect every (varname, i64) pair surfaced by step events.  The
    // Solana recorder writes register values as `ValueRecord::Int`
    // CBOR blobs (see `register_variable_with_full_value` in
    // `src/recorder.rs`); ct-print --full decodes them back to
    // `{"kind":"Int","i":<n>,...}`.  If a different variant surfaces
    // (e.g. a `Raw` 8-byte register snapshot once the recorder learns
    // to surface 64-bit unsigned values that overflow i64), fail
    // loudly so the test author can decide whether to extend the
    // assertions or accept the new variant.
    let observed_vars: Vec<(String, i64)> = events
        .iter()
        .filter(|e| e["kind"] == "step")
        .flat_map(|e| {
            e["vars"]
                .as_array()
                .cloned()
                .unwrap_or_default()
                .into_iter()
        })
        .map(|v| {
            let name = v["varname"]
                .as_str()
                .expect("step var should have a varname")
                .to_string();
            let value = &v["value"];
            assert_eq!(
                value["kind"].as_str(),
                Some("Int"),
                "register `{}` should decode as Int, got {}; \
                 if a new ValueRecord variant has landed for Solana \
                 SBF register values, extend this test to assert on \
                 it explicitly rather than weakening the check",
                name,
                value
            );
            let i = value["i"]
                .as_i64()
                .unwrap_or_else(|| panic!("Int.i must be i64 for `{name}`; got {value}"));
            (name, i)
        })
        .collect();

    // The canonical (10+32)*2+10 = 94 flow seeded by
    // `build_synthetic_regs` above:
    //   r1 = 10 (a)
    //   r2 = 32 (b)
    //   r3 = 42 (sum_val = a + b)
    //   r4 = 84 (doubled = sum_val * 2)
    //   r5 = 94 (final_result = doubled + a)
    //   r0 = 94 (return value)
    // Each (register, value) pair must surface at least once across
    // the step stream.  Same canonical values as cairo / polkavm /
    // etc. — if these six don't surface, that's the bug to chase.
    let expected: &[(&str, i64)] = &[
        ("r1", 10),
        ("r2", 32),
        ("r3", 42),
        ("r4", 84),
        ("r5", 94),
        ("r0", 94),
    ];
    for (name, value) in expected {
        assert!(
            observed_vars.iter().any(|(n, v)| n == name && v == value),
            "expected step variable `{name}` = {value} in --full output; \
             observed = {observed_vars:?}"
        );
    }
}

// ===========================================================================
// CLI env-var contract
// ===========================================================================

/// `CODETRACER_SOLANA_RECORDER_OUT_DIR` must be honoured as a fallback
/// for `--out-dir`.  Convention: `Recorder-CLI-Conventions.md` §5.
///
/// We drive the `--regs <path>` branch (synthetic register trace +
/// minimal ELF for DWARF) so the test does not depend on a built SBF
/// program — see the `record_rejects_missing_regs_file` smoke test for
/// the same shape.
#[test]
fn test_env_out_dir_used_when_flag_omitted() {
    let tmp_dir = tempfile::tempdir().expect("tempdir");
    let env_out_dir = tmp_dir.path().join("via-env");

    // A minimal header-only ELF clears the `\x7fELF` magic-byte gate in
    // `main.rs` so the `--regs` path is taken.  DWARF resolution finds no
    // SBF-mapped lines for this header-only ELF — that is fine; the
    // recorder still produces a `.ct` bundle.  (A real SBF program is not
    // used here so the test does not depend on a built `.so`; an ELF
    // *fixture* rather than the recorder's own binary keeps the test
    // platform-independent — the recorder executable is a PE on Windows.)
    let elf_file = tmp_dir.path().join("dwarf_stub.so");
    write_minimal_sbf_elf(&elf_file);
    let elf_path = &elf_file;

    // Synthetic .regs file (3 snapshots).
    let regs_path = tmp_dir.path().join("trace.regs");
    let mut regs_data = Vec::new();
    for step in 0..3u64 {
        let mut regs = [0u64; 12];
        regs[11] = step;
        for r in &regs {
            regs_data.extend_from_slice(&r.to_le_bytes());
        }
    }
    std::fs::write(&regs_path, &regs_data).unwrap();

    let output = Command::new(env!("CARGO_BIN_EXE_codetracer-solana-recorder"))
        .args(["record"])
        .args(["--regs"])
        .arg(&regs_path)
        .arg(elf_path)
        .env("CODETRACER_SOLANA_RECORDER_OUT_DIR", &env_out_dir)
        // Make sure the env-var doesn't bleed in from the developer's shell.
        .env_remove("CODETRACER_SOLANA_RECORDER_DISABLED")
        .output()
        .expect("failed to run recorder");

    assert!(
        output.status.success(),
        "recorder should succeed when CODETRACER_SOLANA_RECORDER_OUT_DIR is set; \
         stderr: {}",
        String::from_utf8_lossy(&output.stderr)
    );

    // The env-var-supplied output dir must contain the .ct bundle.
    let ct_files: Vec<_> = std::fs::read_dir(&env_out_dir)
        .unwrap_or_else(|e| {
            panic!(
                "expected env-supplied out-dir {:?} to exist after record: {e}",
                env_out_dir
            )
        })
        .filter_map(|e| e.ok())
        .map(|e| e.path())
        .filter(|p| p.extension().is_some_and(|ext| ext == "ct"))
        .collect();
    assert!(
        !ct_files.is_empty(),
        "expected the env-supplied output dir {:?} to receive the .ct trace bundle",
        env_out_dir
    );
}

/// `CODETRACER_SOLANA_RECORDER_DISABLED=1` must skip recording entirely.
/// The recorder process should still exit 0 (the Solana recorder runs
/// the SBF VM itself — so "disabled" simply means "don't write any
/// trace artefacts").
#[test]
fn test_env_disabled_skips_recording() {
    let tmp_dir = tempfile::tempdir().expect("tempdir");
    let out_dir = tmp_dir.path().join("should-stay-empty");

    // A minimal header-only ELF clears the `\x7fELF` magic-byte gate so
    // the recorder reaches the disabled-mode pass-through.  An ELF
    // *fixture* (rather than the recorder's own binary) keeps the test
    // platform-independent — the recorder executable is a PE on Windows.
    let elf_file = tmp_dir.path().join("program.so");
    write_minimal_sbf_elf(&elf_file);

    let output = Command::new(env!("CARGO_BIN_EXE_codetracer-solana-recorder"))
        .args(["record"])
        .arg(&elf_file)
        .args(["--out-dir"])
        .arg(&out_dir)
        .env("CODETRACER_SOLANA_RECORDER_DISABLED", "1")
        .output()
        .expect("failed to run recorder");

    assert!(
        output.status.success(),
        "recorder should succeed in disabled mode; stderr: {}",
        String::from_utf8_lossy(&output.stderr)
    );

    // No trace artefacts of any kind should have been written.
    let no_artefacts = !out_dir.exists()
        || (std::fs::read_dir(&out_dir)
            .map(|rd| rd.filter_map(|e| e.ok()).next().is_none())
            .unwrap_or(true));
    assert!(
        no_artefacts,
        "no trace artefacts should be written when \
         CODETRACER_SOLANA_RECORDER_DISABLED=1; got files in {:?}",
        out_dir
    );
}

/// `--format` is no longer accepted at any level — clap must reject it.
/// Convention: §4 (CTFS-only).  Pre-2026-05-08 the flag existed at both
/// subcommand levels (`record`, `replay`); we exercise each here so a
/// partial regression is caught.
#[test]
fn test_format_flag_rejected_by_clap() {
    let tmp_dir = tempfile::tempdir().expect("tempdir");
    let out_dir = tmp_dir.path().join("traces");
    let elf_path = env!("CARGO_BIN_EXE_codetracer-solana-recorder");

    // record --format json
    let output = Command::new(env!("CARGO_BIN_EXE_codetracer-solana-recorder"))
        .args(["record"])
        .arg(elf_path)
        .args(["--out-dir"])
        .arg(&out_dir)
        .args(["--format", "json"])
        .output()
        .expect("failed to run recorder");

    assert!(
        !output.status.success(),
        "--format should be rejected by clap on `record`; stdout: {}, stderr: {}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );

    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(
        stderr.contains("--format")
            || stderr.contains("unexpected argument")
            || stderr.contains("unrecognized")
            || stderr.contains("found argument"),
        "clap error should mention the unknown --format flag on `record`; \
         got stderr:\n{stderr}"
    );

    // replay --format json (clap should reject the flag before the
    // RPC client even has to do anything).
    let output = Command::new(env!("CARGO_BIN_EXE_codetracer-solana-recorder"))
        .args(["replay"])
        .args(["--signature", "deadbeef"])
        .args(["--format", "json"])
        .output()
        .expect("failed to run recorder");

    assert!(
        !output.status.success(),
        "--format should be rejected by clap on `replay`"
    );
}

/// The CLI binary must not expose a `--format` flag at any level.
/// Convention: `Recorder-CLI-Conventions.md` §4 — recorders are
/// CTFS-only.
#[test]
fn test_no_format_flag_in_help() {
    let bin = env!("CARGO_BIN_EXE_codetracer-solana-recorder");

    for subcmd in [None, Some("record"), Some("replay")] {
        let mut cmd = Command::new(bin);
        if let Some(s) = subcmd {
            cmd.arg(s);
        }
        cmd.arg("--help");

        let output = cmd.output().expect("failed to run --help");
        assert!(
            output.status.success(),
            "--help (subcmd={:?}) should exit 0",
            subcmd
        );

        let help = String::from_utf8_lossy(&output.stdout);
        assert!(
            !help.contains("--format"),
            "--help (subcmd={:?}) must not advertise --format; got:\n{help}",
            subcmd
        );
        assert!(
            !help.contains("CODETRACER_FORMAT"),
            "--help (subcmd={:?}) must not advertise CODETRACER_FORMAT; got:\n{help}",
            subcmd
        );
    }
}

/// `--help` must mention `ct print` so users know where to go for
/// human-readable conversion of the recorded CTFS bundle.
#[test]
fn test_help_mentions_ct_print() {
    let bin = env!("CARGO_BIN_EXE_codetracer-solana-recorder");
    let output = Command::new(bin)
        .arg("--help")
        .output()
        .expect("failed to run --help");
    assert!(output.status.success(), "--help should exit 0");

    let help = String::from_utf8_lossy(&output.stdout);
    assert!(
        help.contains("ct print"),
        "--help must mention `ct print` as the conversion tool; got:\n{help}"
    );
}

// ===========================================================================
// Status, documented options, and DISABLED input checks
// ===========================================================================

/// SBF instruction: 8 bytes, little-endian (`opc`, regs, `off`, `imm`).
fn sbf_insn(opc: u8, dst: u8, src: u8, off: i16, imm: i32) -> [u8; 8] {
    let mut insn = [0u8; 8];
    insn[0] = opc;
    insn[1] = (dst & 0x0f) | ((src & 0x0f) << 4);
    insn[2..4].copy_from_slice(&off.to_le_bytes());
    insn[4..8].copy_from_slice(&imm.to_le_bytes());
    insn
}

/// Write a loadable SBPF v0 shared object whose `.text` is `text`.
///
/// The CLI `record` path loads the file through `solana-sbpf`, so a
/// header-only ELF is not enough: the object needs `ET_DYN`, `EM_BPF`,
/// and a single `.text` section the lenient loader accepts.
fn write_sbpf_program(path: &Path, text: &[u8]) {
    let text_off: u64 = 64;
    let shstrtab = b"\0.text\0.shstrtab\0";
    let shstrtab_off = text_off + text.len() as u64;
    let shoff = (shstrtab_off + shstrtab.len() as u64 + 7) & !7;

    let mut elf = vec![0u8; shoff as usize + 3 * 64];
    elf[0..4].copy_from_slice(b"\x7fELF");
    elf[4] = 2; // ELFCLASS64
    elf[5] = 1; // ELFDATA2LSB
    elf[6] = 1; // EV_CURRENT
    elf[16..18].copy_from_slice(&3u16.to_le_bytes()); // ET_DYN
    elf[18..20].copy_from_slice(&247u16.to_le_bytes()); // EM_BPF
    elf[20..24].copy_from_slice(&1u32.to_le_bytes());
    elf[24..32].copy_from_slice(&text_off.to_le_bytes()); // e_entry
    elf[40..48].copy_from_slice(&shoff.to_le_bytes());
    elf[52..54].copy_from_slice(&64u16.to_le_bytes());
    elf[54..56].copy_from_slice(&56u16.to_le_bytes());
    elf[58..60].copy_from_slice(&64u16.to_le_bytes());
    elf[60..62].copy_from_slice(&3u16.to_le_bytes());
    elf[62..64].copy_from_slice(&2u16.to_le_bytes());
    elf[text_off as usize..text_off as usize + text.len()].copy_from_slice(text);
    elf[shstrtab_off as usize..shstrtab_off as usize + shstrtab.len()].copy_from_slice(shstrtab);

    fn write_shdr(
        elf: &mut [u8],
        at: usize,
        name: u32,
        typ: u32,
        flags: u64,
        addr: u64,
        off: u64,
        size: u64,
        align: u64,
    ) {
        elf[at..at + 4].copy_from_slice(&name.to_le_bytes());
        elf[at + 4..at + 8].copy_from_slice(&typ.to_le_bytes());
        elf[at + 8..at + 16].copy_from_slice(&flags.to_le_bytes());
        elf[at + 16..at + 24].copy_from_slice(&addr.to_le_bytes());
        elf[at + 24..at + 32].copy_from_slice(&off.to_le_bytes());
        elf[at + 32..at + 40].copy_from_slice(&size.to_le_bytes());
        elf[at + 48..at + 56].copy_from_slice(&align.to_le_bytes());
    }

    let sh_text = shoff as usize + 64;
    write_shdr(
        &mut elf,
        sh_text,
        1,
        1,
        6,
        text_off,
        text_off,
        text.len() as u64,
        8,
    );
    let sh_str = shoff as usize + 128;
    write_shdr(
        &mut elf,
        sh_str,
        7,
        3,
        0,
        0,
        shstrtab_off,
        shstrtab.len() as u64,
        1,
    );
    std::fs::write(path, elf).expect("write SBF ELF fixture");
}

fn write_ok_program(path: &Path) {
    // mov64 r0, 0; exit
    let mut text = Vec::new();
    text.extend_from_slice(&sbf_insn(0xb7, 0, 0, 0, 0));
    text.extend_from_slice(&sbf_insn(0x95, 0, 0, 0, 0));
    write_sbpf_program(path, &text);
}

fn write_faulting_program(path: &Path) {
    // mov64 r1, 0; ldxdw r0, [r1+0]; exit  — load from address 0 faults.
    let mut text = Vec::new();
    text.extend_from_slice(&sbf_insn(0xb7, 1, 0, 0, 0));
    text.extend_from_slice(&sbf_insn(0x79, 0, 1, 0, 0));
    text.extend_from_slice(&sbf_insn(0x95, 0, 0, 0, 0));
    write_sbpf_program(path, &text);
}

fn write_infinite_loop_program(path: &Path) {
    // ja -1 — spins until the instruction meter is exhausted.
    write_sbpf_program(path, &sbf_insn(0x05, 0, 0, -1, 0));
}

fn out_dir_has_ct(out_dir: &Path) -> bool {
    std::fs::read_dir(out_dir)
        .ok()
        .into_iter()
        .flatten()
        .filter_map(|e| e.ok())
        .any(|e| e.path().extension().is_some_and(|ext| ext == "ct"))
}

/// A VM fault still writes the partial trace, and the process status is
/// not 0: the recording is useful, the run did not succeed.
#[test]
fn record_failed_vm_run_writes_trace_and_exits_nonzero() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let elf = tmp.path().join("fault.so");
    write_faulting_program(&elf);
    let out_dir = tmp.path().join("traces");

    let output = cargo_bin()
        .args(["record", "-o"])
        .arg(&out_dir)
        .arg(&elf)
        .env_remove("CODETRACER_SOLANA_RECORDER_DISABLED")
        .output()
        .expect("failed to run");

    assert!(
        !output.status.success(),
        "record of a program that faults in the VM must not exit 0; stderr: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert!(
        out_dir_has_ct(&out_dir),
        "the partial recording of a failed run must still be written; stderr: {}",
        String::from_utf8_lossy(&output.stderr)
    );
}

/// Hitting the instruction limit is a failed run: keep the trace, status
/// is not 0.
#[test]
fn record_instruction_limit_writes_trace_and_exits_nonzero() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let elf = tmp.path().join("loop.so");
    write_infinite_loop_program(&elf);
    let out_dir = tmp.path().join("traces");

    let output = cargo_bin()
        .args(["record", "-o"])
        .arg(&out_dir)
        .arg(&elf)
        .env_remove("CODETRACER_SOLANA_RECORDER_DISABLED")
        .output()
        .expect("failed to run");

    assert!(
        !output.status.success(),
        "record of a program that reaches the instruction limit must not exit 0; stderr: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert!(
        out_dir_has_ct(&out_dir),
        "the partial recording of an instruction-limit run must still be written; stderr: {}",
        String::from_utf8_lossy(&output.stderr)
    );
}

/// README: `record --regs trace.regs --elf program.so`. The positional
/// ELF is not required when `--elf` names the program.
#[test]
fn record_readme_regs_and_elf_flags_succeed() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let elf = tmp.path().join("program.so");
    write_minimal_sbf_elf(&elf);
    let regs = tmp.path().join("trace.regs");
    std::fs::write(&regs, build_synthetic_regs()).unwrap();
    let out_dir = tmp.path().join("traces");

    let output = cargo_bin()
        .args(["record", "--regs"])
        .arg(&regs)
        .args(["--elf"])
        .arg(&elf)
        .args(["--out-dir"])
        .arg(&out_dir)
        .env_remove("CODETRACER_SOLANA_RECORDER_DISABLED")
        .output()
        .expect("failed to run");

    assert!(
        output.status.success(),
        "README command `record --regs … --elf …` must succeed; stderr: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert!(
        out_dir_has_ct(&out_dir),
        "README record command must write a .ct bundle"
    );
}

/// `--elf` without `--regs` must still be honoured: a missing file is
/// noticed, and a present file is accepted as the program when the
/// positional ELF is omitted.
#[test]
fn record_elf_flag_without_regs_is_honoured() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let program = tmp.path().join("program.so");
    write_ok_program(&program);
    let out_dir = tmp.path().join("traces");

    let missing = cargo_bin()
        .args(["record"])
        .arg(&program)
        .args(["--elf", "/nonexistent/unstripped.so", "--out-dir"])
        .arg(&out_dir)
        .env_remove("CODETRACER_SOLANA_RECORDER_DISABLED")
        .output()
        .expect("failed to run");
    assert!(
        !missing.status.success(),
        "`--elf` naming a missing file must fail even without `--regs`; stderr: {}",
        String::from_utf8_lossy(&missing.stderr)
    );

    let out_dir_elf_only = tmp.path().join("traces-elf-only");
    let elf_only = cargo_bin()
        .args(["record", "--elf"])
        .arg(&program)
        .args(["--out-dir"])
        .arg(&out_dir_elf_only)
        .env_remove("CODETRACER_SOLANA_RECORDER_DISABLED")
        .output()
        .expect("failed to run");
    assert!(
        elf_only.status.success(),
        "`record --elf program.so` must execute that ELF; stderr: {}",
        String::from_utf8_lossy(&elf_only.stderr)
    );
    assert!(
        out_dir_has_ct(&out_dir_elf_only),
        "`record --elf` must write a .ct bundle"
    );
}

/// DISABLED still validates `replay --signature` locally. An ill-formed
/// signature is refused without contacting RPC.
#[test]
fn disabled_replay_rejects_invalid_signature_without_network() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let output = cargo_bin()
        .args([
            "replay",
            "--signature",
            "deadbeef",
            "--rpc-url",
            "http://127.0.0.1:1",
            "--out-dir",
        ])
        .arg(tmp.path().join("out"))
        .env("CODETRACER_SOLANA_RECORDER_DISABLED", "1")
        .output()
        .expect("failed to run");

    assert!(
        !output.status.success(),
        "DISABLED replay with an invalid signature must not exit 0; stderr: {}",
        String::from_utf8_lossy(&output.stderr)
    );
}

/// A well-formed signature with DISABLED must skip without fetching:
/// an unreachable RPC URL is never contacted.
#[test]
fn disabled_replay_skips_without_contacting_rpc() {
    let tmp = tempfile::tempdir().expect("tempdir");
    // 64 zero bytes in base-58: a syntactically valid signature (leading
    // zero bytes encode as `1`).
    let signature = "1".repeat(64);
    let output = cargo_bin()
        .args([
            "replay",
            "--signature",
            &signature,
            "--rpc-url",
            "http://127.0.0.1:1",
            "--out-dir",
        ])
        .arg(tmp.path().join("out"))
        .env("CODETRACER_SOLANA_RECORDER_DISABLED", "1")
        .output()
        .expect("failed to run");

    assert!(
        output.status.success(),
        "DISABLED replay with a valid signature must skip without RPC; stderr: {}",
        String::from_utf8_lossy(&output.stderr)
    );
}

/// DISABLED still notices a missing `--bundle` file.
#[test]
fn disabled_replay_bundle_rejects_missing_file() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let output = cargo_bin()
        .args([
            "replay-bundle",
            "--bundle",
            "/nonexistent/bundle.json",
            "--out-dir",
        ])
        .arg(tmp.path().join("out"))
        .env("CODETRACER_SOLANA_RECORDER_DISABLED", "1")
        .output()
        .expect("failed to run");

    assert!(
        !output.status.success(),
        "DISABLED replay-bundle with a missing file must not exit 0; stderr: {}",
        String::from_utf8_lossy(&output.stderr)
    );
}

/// DISABLED still notices a missing `--regs` file.
#[test]
fn disabled_record_rejects_missing_regs_file() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let elf = tmp.path().join("program.so");
    write_minimal_sbf_elf(&elf);
    let output = cargo_bin()
        .args(["record", "--regs", "/nonexistent/trace.regs", "--out-dir"])
        .arg(tmp.path().join("out"))
        .arg(&elf)
        .env("CODETRACER_SOLANA_RECORDER_DISABLED", "1")
        .output()
        .expect("failed to run");

    assert!(
        !output.status.success(),
        "DISABLED record with a missing --regs file must not exit 0; stderr: {}",
        String::from_utf8_lossy(&output.stderr)
    );
}

/// DISABLED applies to `replay-stream`: recording is skipped, and
/// malformed input is still refused.
#[test]
fn disabled_replay_stream_skips_recording_and_checks_input() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let out_dir = tmp.path().join("stream-out");

    let skipped = cargo_bin()
        .args(["replay-stream", "--out-dir"])
        .arg(&out_dir)
        .env("CODETRACER_SOLANA_RECORDER_DISABLED", "1")
        .stdin(std::process::Stdio::piped())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped())
        .spawn()
        .and_then(|mut child| {
            use std::io::Write;
            child
                .stdin
                .as_mut()
                .unwrap()
                .write_all(b"{\"op\":\"init\",\"sysvars\":[],\"features\":[]}\n")?;
            child.wait_with_output()
        })
        .expect("failed to run replay-stream");

    assert!(
        skipped.status.success(),
        "DISABLED replay-stream with valid input must exit 0; stderr: {}",
        String::from_utf8_lossy(&skipped.stderr)
    );
    let stderr = String::from_utf8_lossy(&skipped.stderr);
    assert!(
        stderr.contains("CODETRACER_SOLANA_RECORDER_DISABLED"),
        "DISABLED replay-stream must report that recording was skipped; stderr: {stderr}"
    );
    assert!(
        !out_dir.join("traces").exists() && !out_dir.join("verdicts.jsonl").exists(),
        "DISABLED replay-stream must not write replay artefacts"
    );

    let bad = cargo_bin()
        .args(["replay-stream", "--out-dir"])
        .arg(tmp.path().join("stream-bad"))
        .env("CODETRACER_SOLANA_RECORDER_DISABLED", "1")
        .stdin(std::process::Stdio::piped())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped())
        .spawn()
        .and_then(|mut child| {
            use std::io::Write;
            child
                .stdin
                .as_mut()
                .unwrap()
                .write_all(b"this is not a stream operation\n")?;
            child.wait_with_output()
        })
        .expect("failed to run replay-stream");

    assert!(
        !bad.status.success(),
        "DISABLED replay-stream must still reject malformed input; stderr: {}",
        String::from_utf8_lossy(&bad.stderr)
    );
}

/// Time limit for a protocol step or a replay that should finish promptly.
/// A hang is a failure: the test panics instead of blocking forever.
const CLI_STEP_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(10);

fn spawn_stdout_lines(
    stdout: std::process::ChildStdout,
) -> std::sync::mpsc::Receiver<std::io::Result<String>> {
    let (tx, rx) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        use std::io::BufRead;
        let mut reader = std::io::BufReader::new(stdout);
        loop {
            let mut line = String::new();
            match reader.read_line(&mut line) {
                Ok(0) => break,
                Ok(_) => {
                    if tx.send(Ok(line)).is_err() {
                        break;
                    }
                }
                Err(e) => {
                    let _ = tx.send(Err(e));
                    break;
                }
            }
        }
    });
    rx
}

fn read_line_timeout(
    rx: &std::sync::mpsc::Receiver<std::io::Result<String>>,
    what: &str,
) -> String {
    match rx.recv_timeout(CLI_STEP_TIMEOUT) {
        Ok(Ok(line)) if !line.trim().is_empty() => line,
        Ok(Ok(_)) => panic!("{what}: stdout closed before an answer arrived"),
        Ok(Err(e)) => panic!("{what}: failed to read answer: {e}"),
        Err(_) => panic!("{what}: timed out waiting for an answer (hang)"),
    }
}

fn wait_child_timeout(child: &mut std::process::Child, what: &str) -> std::process::ExitStatus {
    let start = std::time::Instant::now();
    loop {
        match child.try_wait() {
            Ok(Some(status)) => return status,
            Ok(None) if start.elapsed() > CLI_STEP_TIMEOUT => {
                let _ = child.kill();
                let _ = child.wait();
                panic!("{what}: timed out waiting for the process to exit (hang)");
            }
            Ok(None) => {
                // Yield until the child exits or the time limit is reached.
                // This is a poll, not a sleep used as synchronisation.
                std::thread::yield_now();
            }
            Err(e) => panic!("{what}: wait failed: {e}"),
        }
    }
}

fn json_field<'a>(line: &'a str, key: &str) -> Option<&'a str> {
    // Compact serde_json output: `"key":value`. Enough to check protocol shape
    // without pulling serde_json into this integration test.
    let needle = format!("\"{key}\":");
    let rest = line.split(&needle).nth(1)?;
    Some(rest.trim_start())
}

/// DISABLED `replay-stream` must answer each operation before stdin is
/// closed. The protocol is one answer per operation: a caller that writes
/// `init` and waits would otherwise hang.
#[test]
fn disabled_replay_stream_answers_each_operation_before_stdin_closes() {
    use std::io::Write;
    use std::process::Stdio;

    let tmp = tempfile::tempdir().expect("tempdir");
    let out_dir = tmp.path().join("stream-interactive");

    let mut child = cargo_bin()
        .args(["replay-stream", "--out-dir"])
        .arg(&out_dir)
        .env("CODETRACER_SOLANA_RECORDER_DISABLED", "1")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("spawn DISABLED replay-stream");

    let mut stdin = child.stdin.take().expect("stdin");
    let answers = spawn_stdout_lines(child.stdout.take().expect("stdout"));

    stdin
        .write_all(b"{\"op\":\"init\",\"sysvars\":[],\"features\":[]}\n")
        .expect("write init");
    stdin.flush().expect("flush init");

    let init_answer = read_line_timeout(&answers, "DISABLED replay-stream init");
    assert!(
        json_field(&init_answer, "op").is_some_and(|v| v.starts_with("\"init\"")),
        "DISABLED init answer must have the same shape as normal mode (op=init); got {init_answer}"
    );
    assert!(
        json_field(&init_answer, "ok").is_some_and(|v| v.starts_with("true")),
        "DISABLED init answer must report ok; got {init_answer}"
    );

    stdin.write_all(b"{\"op\":\"held\"}\n").expect("write held");
    stdin.flush().expect("flush held");

    let held_answer = read_line_timeout(&answers, "DISABLED replay-stream held");
    assert!(
        json_field(&held_answer, "op").is_some_and(|v| v.starts_with("\"held\"")),
        "DISABLED held answer must have the same shape as normal mode (op=held); got {held_answer}"
    );
    assert!(
        json_field(&held_answer, "held").is_some(),
        "DISABLED held answer must include the held count; got {held_answer}"
    );

    drop(stdin);
    let status = wait_child_timeout(&mut child, "DISABLED replay-stream exit");
    let mut stderr = String::new();
    if let Some(mut err) = child.stderr.take() {
        use std::io::Read;
        let _ = err.read_to_string(&mut stderr);
    }
    assert!(
        status.success(),
        "DISABLED replay-stream must exit 0 after answering; stderr: {stderr}"
    );
    assert!(
        !out_dir.join("traces").exists() && !out_dir.join("verdicts.jsonl").exists(),
        "DISABLED replay-stream must not write replay artefacts"
    );
}

fn empty_replay_bundle_json() -> &'static str {
    "{\"format\":\"codetracer-solana/replay-bundle@1\",\"cluster\":\"test\",\"sysvars\":[],\"features\":[],\"accounts\":[],\"transactions\":[]}\n"
}

fn assert_bundle_replay_wrote_outputs(out_dir: &Path, stderr: &str) {
    assert!(
        out_dir.join("verdicts.jsonl").is_file(),
        "replay-bundle must write verdicts.jsonl; stderr: {stderr}"
    );
    assert!(
        out_dir.join("held-state.json").is_file(),
        "replay-bundle must write held-state.json; stderr: {stderr}"
    );
}

/// `replay-bundle --bundle /dev/stdin` must read the pipe once. A second
/// open sees EOF and the replay never runs.
#[test]
fn replay_bundle_reads_stdin_once() {
    #[cfg(not(unix))]
    {
        eprintln!(
            "skip replay_bundle_reads_stdin_once: /dev/stdin is a Unix path; \
             Windows has no equivalent the CLI can open twice by name"
        );
        return;
    }

    #[cfg(unix)]
    {
        use std::io::Write;
        use std::process::Stdio;

        let tmp = tempfile::tempdir().expect("tempdir");
        let out_dir = tmp.path().join("from-stdin");
        let mut child = cargo_bin()
            .args(["replay-bundle", "--bundle", "/dev/stdin", "--out-dir"])
            .arg(&out_dir)
            .env_remove("CODETRACER_SOLANA_RECORDER_DISABLED")
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .expect("spawn replay-bundle");

        child
            .stdin
            .take()
            .expect("stdin")
            .write_all(empty_replay_bundle_json().as_bytes())
            .expect("write bundle to stdin");

        let status = wait_child_timeout(&mut child, "replay-bundle /dev/stdin");
        let mut stderr = String::new();
        if let Some(mut err) = child.stderr.take() {
            use std::io::Read;
            let _ = err.read_to_string(&mut stderr);
        }
        assert!(
            status.success(),
            "replay-bundle --bundle /dev/stdin must succeed when the bundle is piped in; stderr: {stderr}"
        );
        assert_bundle_replay_wrote_outputs(&out_dir, &stderr);
    }
}

/// A named pipe writer that is guaranteed to be unblocked and joined without
/// blocking even if the child exits early or times out.
#[cfg(unix)]
struct FifoWriterGuard {
    fifo: PathBuf,
    writer: Option<std::thread::JoinHandle<std::io::Result<()>>>,
}

#[cfg(unix)]
impl FifoWriterGuard {
    fn spawn(fifo: PathBuf, payload: Vec<u8>) -> Self {
        use std::io::Write;
        let writer_fifo = fifo.clone();
        let writer = std::thread::spawn(move || -> std::io::Result<()> {
            let mut file = std::fs::OpenOptions::new().write(true).open(&writer_fifo)?;
            file.write_all(&payload)
        });
        Self {
            fifo,
            writer: Some(writer),
        }
    }

    fn finish(mut self) -> Option<std::io::Result<()>> {
        self.join_nonblocking()
    }

    fn join_nonblocking(&mut self) -> Option<std::io::Result<()>> {
        use std::time::{Duration, Instant};
        let handle = self.writer.take()?;
        let deadline = Instant::now() + Duration::from_secs(5);
        while !handle.is_finished() && Instant::now() < deadline {
            // Opening a POSIX FIFO with `O_RDWR` never blocks even when no
            // writer is present, while immediately unblocking a writer still
            // waiting in `open(O_WRONLY)` (and dropping the handle closes the
            // read end so a blocked write finishes with EPIPE).
            let _ = std::fs::OpenOptions::new()
                .read(true)
                .write(true)
                .open(&self.fifo);
            std::thread::sleep(Duration::from_millis(10));
        }
        if handle.is_finished() {
            Some(handle.join().expect("fifo writer thread panicked"))
        } else {
            None
        }
    }
}

#[cfg(unix)]
impl Drop for FifoWriterGuard {
    fn drop(&mut self) {
        let _ = self.join_nonblocking();
    }
}

/// A named pipe can be opened only while a writer is present. Opening the
/// bundle twice hangs on the second open.
#[test]
fn replay_bundle_reads_named_pipe_once() {
    #[cfg(not(unix))]
    {
        eprintln!(
            "skip replay_bundle_reads_named_pipe_once: POSIX FIFOs (mkfifo) \
             are not available on this platform"
        );
        return;
    }

    #[cfg(unix)]
    {
        use std::process::Stdio;

        let tmp = tempfile::tempdir().expect("tempdir");
        let fifo = tmp.path().join("bundle.fifo");
        let mkfifo = Command::new("mkfifo")
            .arg(&fifo)
            .status()
            .expect("run mkfifo");
        assert!(mkfifo.success(), "mkfifo must create the named pipe");

        let out_dir = tmp.path().join("from-fifo");
        let mut child = cargo_bin()
            .args(["replay-bundle", "--bundle"])
            .arg(&fifo)
            .args(["--out-dir"])
            .arg(&out_dir)
            .env_remove("CODETRACER_SOLANA_RECORDER_DISABLED")
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .expect("spawn replay-bundle");

        let writer =
            FifoWriterGuard::spawn(fifo.clone(), empty_replay_bundle_json().as_bytes().to_vec());

        let status = wait_child_timeout(&mut child, "replay-bundle named pipe");
        let write_res = writer.finish();
        let mut stderr = String::new();
        if let Some(mut err) = child.stderr.take() {
            use std::io::Read;
            let _ = err.read_to_string(&mut stderr);
        }
        assert!(
            status.success(),
            "replay-bundle must read a named pipe once and finish; stderr: {stderr}"
        );
        write_res
            .expect("fifo writer should finish within deadline")
            .expect("fifo write should succeed");
        assert_bundle_replay_wrote_outputs(&out_dir, &stderr);
    }
}

/// `--elf` pointing at a named pipe that is written once must be read once
/// (both with `--regs` and when executing the positional program directly).
#[test]
fn record_elf_override_reads_named_pipe_once() {
    #[cfg(not(unix))]
    {
        eprintln!(
            "skip record_elf_override_reads_named_pipe_once: POSIX FIFOs (mkfifo) \
             are not available on this platform"
        );
        return;
    }

    #[cfg(unix)]
    {
        use std::process::Stdio;

        let tmp = tempfile::tempdir().expect("tempdir");
        let program = tmp.path().join("program.so");
        write_ok_program(&program);
        let elf_bytes = std::fs::read(&program).expect("read program bytes");
        let regs = tmp.path().join("trace.regs");
        std::fs::write(&regs, build_synthetic_regs()).expect("write regs");

        // Case 1: `record program.so --regs trace.regs --elf debug.fifo`
        let fifo_regs = tmp.path().join("debug-regs.fifo");
        assert!(
            Command::new("mkfifo")
                .arg(&fifo_regs)
                .status()
                .expect("run mkfifo")
                .success(),
            "mkfifo must create debug-regs.fifo"
        );
        let out_regs = tmp.path().join("out-regs");
        let mut child = cargo_bin()
            .args(["record"])
            .arg(&program)
            .args(["--regs"])
            .arg(&regs)
            .args(["--elf"])
            .arg(&fifo_regs)
            .args(["--out-dir"])
            .arg(&out_regs)
            .env_remove("CODETRACER_SOLANA_RECORDER_DISABLED")
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .expect("spawn record --regs --elf fifo");
        let writer = FifoWriterGuard::spawn(fifo_regs.clone(), elf_bytes.clone());
        let status = wait_child_timeout(&mut child, "record --regs --elf named pipe");
        let write_res = writer.finish();
        let mut stderr = String::new();
        if let Some(mut err) = child.stderr.take() {
            use std::io::Read;
            let _ = err.read_to_string(&mut stderr);
        }
        assert!(
            status.success(),
            "record --regs --elf debug.fifo must read the FIFO once and succeed; stderr: {stderr}"
        );
        write_res
            .expect("fifo writer should finish within deadline")
            .expect("fifo write should succeed");
        assert!(
            out_dir_has_ct(&out_regs),
            "record --regs --elf debug.fifo must write a .ct bundle"
        );

        // Case 2: `record program.so --elf debug.fifo` (VM execution path)
        let fifo_vm = tmp.path().join("debug-vm.fifo");
        assert!(
            Command::new("mkfifo")
                .arg(&fifo_vm)
                .status()
                .expect("run mkfifo")
                .success(),
            "mkfifo must create debug-vm.fifo"
        );
        let out_vm = tmp.path().join("out-vm");
        let mut child = cargo_bin()
            .args(["record"])
            .arg(&program)
            .args(["--elf"])
            .arg(&fifo_vm)
            .args(["--out-dir"])
            .arg(&out_vm)
            .env_remove("CODETRACER_SOLANA_RECORDER_DISABLED")
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .expect("spawn record --elf fifo");
        let writer = FifoWriterGuard::spawn(fifo_vm.clone(), elf_bytes);
        let status = wait_child_timeout(&mut child, "record --elf named pipe");
        let write_res = writer.finish();
        let mut stderr = String::new();
        if let Some(mut err) = child.stderr.take() {
            use std::io::Read;
            let _ = err.read_to_string(&mut stderr);
        }
        assert!(
            status.success(),
            "record program.so --elf debug.fifo must read the FIFO once and succeed; stderr: {stderr}"
        );
        write_res
            .expect("fifo writer should finish within deadline")
            .expect("fifo write should succeed");
        assert!(
            out_dir_has_ct(&out_vm),
            "record program.so --elf debug.fifo must write a .ct bundle"
        );
    }
}
