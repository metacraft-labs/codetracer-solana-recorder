//! Solana construct coverage on real, compiled programs.
//!
//! Each test compiles one fixture program from `test-programs/solana/` with
//! `cargo-build-sbf` (`opt-level = 0`, debug info kept, unstripped), records
//! the ELF with the recorder binary (`record <elf> --out-dir <dir>`), and
//! decodes the `.ct` container with `ct-print --full --strip-paths`.  The
//! fixture is compiled as a module of a scratch `cdylib` whose `entrypoint`
//! calls the fixture's entry function with fixed arguments, so the trace
//! shows the fixture's own source lines, functions and DWARF-described
//! locals.
//!
//! Every assertion is about the SOURCE program: which lines ran, which
//! functions were entered, what the program logged, and which named locals
//! held which values.  Nothing is mocked: the compiler, the SBF VM, the
//! DWARF reader, the trace writer and ct-print are the real ones.  The
//! locals come from DWARF, never from the source text.
//!
//! The real-SDK programs in `test-programs/solana-sdk/` (`solana-program`
//! with `solana-system-interface`, `spl-token`, `anchor-lang`) are whole
//! crates, built `--locked` against their committed lockfiles, each with
//! an `entrypoint` that builds its accounts.  The compute-unit test also
//! runs its ELF in LiteSVM, which executes it in agave's own runtime: that
//! is the reference the recorder is compared with, not a mock.
//!
//! Prerequisites: `cargo-build-sbf` on `PATH`, and `ct-print` built in the
//! sibling `codetracer-trace-format-nim` checkout.  When either is missing
//! the tests FAIL naming it; they never pass without having recorded
//! anything.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::Mutex;

use serde_json::Value;

const CRATE_NAME: &str = "ct_solana_construct";

fn find_on_path(tool: &str) -> Option<PathBuf> {
    let path = std::env::var_os("PATH")?;
    std::env::split_paths(&path)
        .map(|dir| dir.join(tool))
        .find(|candidate| candidate.is_file())
}

fn ct_print() -> PathBuf {
    let p = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("..")
        .join("codetracer-trace-format-nim")
        .join(format!("ct-print{}", std::env::consts::EXE_SUFFIX));
    assert!(
        p.is_file(),
        "missing prerequisite: ct-print is not built at {}. Build it in the sibling \
         codetracer-trace-format-nim checkout.",
        p.display()
    );
    p
}

fn fixture_path(fixture: &str) -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("test-programs")
        .join("solana")
        .join(fixture)
        .canonicalize()
        .expect("the committed fixture program must exist")
}

/// `cargo-build-sbf` prepares a shared SDK directory on first use and races
/// with itself when two builds start at once; the cache also lets two tests
/// share one recording of the same program.
static RECORDINGS: Mutex<BTreeMap<String, (Value, Vec<u8>)>> = Mutex::new(BTreeMap::new());

/// Compile `fixture` with `entrypoint` calling `entry` (an expression over
/// the module `fixture`), record it, and return ct-print's `--full` document.
fn record_fixture(fixture: &str, entry: &str) -> Value {
    record_fixture_with_elf(fixture, entry).0
}

/// [`record_fixture`], also returning the compiled ELF that was recorded.
fn record_fixture_with_elf(fixture: &str, entry: &str) -> (Value, Vec<u8>) {
    let mut recordings = RECORDINGS.lock().unwrap_or_else(|e| e.into_inner());
    let key = format!("{fixture}\0{entry}");
    if let Some(recording) = recordings.get(&key) {
        return recording.clone();
    }
    let cargo_build_sbf = find_on_path("cargo-build-sbf").unwrap_or_else(|| {
        panic!(
            "missing prerequisite: `cargo-build-sbf` is not on PATH. These tests compile real \
             Solana programs; run them inside the repo's dev shell (`nix develop`), which \
             provides it."
        )
    });
    let ct_print = ct_print();

    let scratch = tempfile::tempdir().expect("create scratch dir");
    let crate_dir = scratch.path().join("sbf_program");
    std::fs::create_dir_all(crate_dir.join("src")).unwrap();
    std::fs::write(
        crate_dir.join("Cargo.toml"),
        format!(
            "[package]\nname = \"{CRATE_NAME}\"\nversion = \"0.1.0\"\nedition = \"2021\"\n\n\
             [lib]\ncrate-type = [\"cdylib\"]\npath = \"src/lib.rs\"\n\n[dependencies]\n\n\
             [profile.release]\nopt-level = 0\ndebug = true\nstrip = \"none\"\nlto = \"off\"\n\
             overflow-checks = true\n\n[workspace]\n"
        ),
    )
    .unwrap();
    std::fs::write(
        crate_dir.join("src").join("lib.rs"),
        format!(
            "#![allow(dead_code, unused)]\n#[path = {:?}]\nmod fixture;\n\n\
             #[no_mangle]\npub extern \"C\" fn entrypoint(_input: *mut u8) -> u64 {{\n    \
             core::hint::black_box({entry});\n    0\n}}\n",
            fixture_path(fixture).to_string_lossy()
        ),
    )
    .unwrap();

    let target_dir = crate_dir.join("target");
    let build = Command::new(&cargo_build_sbf)
        .arg("--manifest-path")
        .arg(crate_dir.join("Cargo.toml"))
        .env("CARGO_TARGET_DIR", &target_dir)
        .env_remove("RUSTFLAGS")
        .output()
        .expect("run cargo-build-sbf");
    assert!(
        build.status.success(),
        "cargo-build-sbf failed for {fixture}:\nstdout: {}\nstderr: {}",
        String::from_utf8_lossy(&build.stdout),
        String::from_utf8_lossy(&build.stderr)
    );
    let elf = target_dir
        .join("sbpf-solana-solana")
        .join("release")
        .join(format!("{CRATE_NAME}.so"));
    assert!(elf.is_file(), "no unstripped ELF at {}", elf.display());

    let out_dir = scratch.path().join("trace");
    let record = Command::new(env!("CARGO_BIN_EXE_codetracer-solana-recorder"))
        .arg("record")
        .arg(&elf)
        .arg("--out-dir")
        .arg(&out_dir)
        .output()
        .expect("run the recorder");
    assert!(
        record.status.success(),
        "recorder failed for {fixture}:\nstdout: {}\nstderr: {}",
        String::from_utf8_lossy(&record.stdout),
        String::from_utf8_lossy(&record.stderr)
    );
    let ct = std::fs::read_dir(&out_dir)
        .unwrap_or_else(|e| panic!("read {}: {e}", out_dir.display()))
        .filter_map(|e| e.ok())
        .map(|e| e.path())
        .find(|p| p.extension().is_some_and(|x| x == "ct"))
        .unwrap_or_else(|| panic!("no .ct container in {}", out_dir.display()));
    let output = Command::new(&ct_print)
        .args(["--full", "--strip-paths"])
        .arg(&ct)
        .output()
        .expect("run ct-print --full");
    assert!(
        output.status.success(),
        "ct-print --full failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    let doc: Value =
        serde_json::from_slice(&output.stdout).expect("ct-print --full must emit valid JSON");
    let elf = std::fs::read(&elf).unwrap_or_else(|e| panic!("read {}: {e}", elf.display()));
    recordings.insert(key, (doc.clone(), elf.clone()));
    (doc, elf)
}

/// Build the real-SDK fixture crate `test-programs/solana-sdk/<name>` with
/// `cargo-build-sbf` (`--locked`, against its committed `Cargo.lock`),
/// record its ELF and return ct-print's `--full` document.  Each crate
/// has its own `entrypoint` that builds the accounts and instruction data
/// (the `record` command passes none) and calls the program with them.
fn record_sdk_crate(name: &str) -> Value {
    let mut recordings = RECORDINGS.lock().unwrap_or_else(|e| e.into_inner());
    let key = format!("sdk\0{name}");
    if let Some(recording) = recordings.get(&key) {
        return recording.0.clone();
    }
    let cargo_build_sbf = find_on_path("cargo-build-sbf").unwrap_or_else(|| {
        panic!(
            "missing prerequisite: `cargo-build-sbf` is not on PATH. These tests compile real \
             Solana programs; run them inside the repo's dev shell (`nix develop`), which \
             provides it."
        )
    });
    let ct_print = ct_print();
    let manifest = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("test-programs")
        .join("solana-sdk")
        .join(name)
        .join("Cargo.toml");
    // Kept between runs (under `target/`), so the SDK is compiled once.
    let target_dir = PathBuf::from(env!("CARGO_TARGET_TMPDIR"))
        .join("solana-sdk")
        .join(name);
    let build = Command::new(&cargo_build_sbf)
        .arg("--manifest-path")
        .arg(&manifest)
        .args(["--", "--locked"])
        .env("CARGO_TARGET_DIR", &target_dir)
        .env_remove("RUSTFLAGS")
        .output()
        .expect("run cargo-build-sbf");
    assert!(
        build.status.success(),
        "cargo-build-sbf failed for {name}:\nstdout: {}\nstderr: {}",
        String::from_utf8_lossy(&build.stdout),
        String::from_utf8_lossy(&build.stderr)
    );
    let elf = target_dir
        .join("sbpf-solana-solana")
        .join("release")
        .join(format!("{name}.so"));
    assert!(elf.is_file(), "no unstripped ELF at {}", elf.display());

    let scratch = tempfile::tempdir().expect("create scratch dir");
    let out_dir = scratch.path().join("trace");
    let record = Command::new(env!("CARGO_BIN_EXE_codetracer-solana-recorder"))
        .arg("record")
        .arg(&elf)
        .arg("--out-dir")
        .arg(&out_dir)
        .output()
        .expect("run the recorder");
    assert!(
        record.status.success(),
        "recorder failed for {name}:\nstdout: {}\nstderr: {}",
        String::from_utf8_lossy(&record.stdout),
        String::from_utf8_lossy(&record.stderr)
    );
    let ct = std::fs::read_dir(&out_dir)
        .unwrap_or_else(|e| panic!("read {}: {e}", out_dir.display()))
        .filter_map(|e| e.ok())
        .map(|e| e.path())
        .find(|p| p.extension().is_some_and(|x| x == "ct"))
        .unwrap_or_else(|| panic!("no .ct container in {}", out_dir.display()));
    let output = Command::new(&ct_print)
        .args(["--full", "--strip-paths"])
        .arg(&ct)
        .output()
        .expect("run ct-print --full");
    assert!(
        output.status.success(),
        "ct-print --full failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    let doc: Value =
        serde_json::from_slice(&output.stdout).expect("ct-print --full must emit valid JSON");
    let elf = std::fs::read(&elf).unwrap_or_else(|e| panic!("read {}: {e}", elf.display()));
    recordings.insert(key, (doc.clone(), elf));
    doc
}

// ===========================================================================
// Reading the document
// ===========================================================================

fn events(doc: &Value) -> &Vec<Value> {
    doc["events"].as_array().expect("events array")
}

fn basename(path: &str) -> &str {
    Path::new(path)
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or(path)
}

/// `(line, vars)` of every step in `fixture`'s source file, in order.
fn fixture_steps<'a>(doc: &'a Value, fixture: &str) -> Vec<(u64, &'a Vec<Value>)> {
    static EMPTY: Vec<Value> = Vec::new();
    events(doc)
        .iter()
        .filter(|e| e["kind"] == "step")
        .filter(|e| e["path"].as_str().is_some_and(|p| basename(p) == fixture))
        .map(|e| {
            (
                e["line"].as_u64().expect("step line"),
                e["vars"].as_array().unwrap_or(&EMPTY),
            )
        })
        .collect()
}

/// Every value `name` was recorded with, in step order.
fn values_of<'a>(doc: &'a Value, fixture: &str, name: &str) -> Vec<&'a Value> {
    fixture_steps(doc, fixture)
        .into_iter()
        .flat_map(|(_, vars)| vars.iter())
        .filter(|v| v["varname"] == name)
        .map(|v| &v["value"])
        .collect()
}

/// The last value `name` was recorded with.
fn last_value<'a>(doc: &'a Value, fixture: &str, name: &str) -> &'a Value {
    values_of(doc, fixture, name)
        .last()
        .copied()
        .unwrap_or_else(|| panic!("no recorded value for `{name}` in {fixture}"))
}

fn call_sequence(doc: &Value) -> Vec<String> {
    events(doc)
        .iter()
        .filter(|e| e["kind"] == "call_entry")
        .map(|e| e["function"].as_str().unwrap_or("").to_string())
        .collect()
}

/// `(io_kind, metadata, text)` of every io event, in order.
fn io_events(doc: &Value) -> Vec<(String, String, String)> {
    events(doc)
        .iter()
        .filter(|e| e["kind"] == "io" || e["kind"] == "io_event")
        .map(|e| {
            let s = |k: &str| e[k].as_str().unwrap_or("").to_string();
            let text = e["text"]
                .as_str()
                .or_else(|| e["content"].as_str())
                .unwrap_or("")
                .to_string();
            (s("io_kind"), s("metadata"), text)
        })
        .collect()
}

fn type_name(doc: &Value, value: &Value) -> String {
    let id = value["type_id"].as_u64().expect("value type_id") as usize;
    doc["types"][id].as_str().unwrap_or("").to_string()
}

/// `value` with every reference followed.
fn deref(value: &Value) -> &Value {
    let mut v = value;
    while v["kind"] == "Reference" {
        v = &v["dereferenced"];
    }
    v
}

fn int(value: &Value) -> i64 {
    let v = deref(value);
    assert_eq!(v["kind"], "Int", "expected an Int, got {v}");
    v["i"].as_i64().expect("Int value")
}

/// The integer elements of a `Sequence`, checking whether it is a slice.
fn ints(value: &Value, is_slice: bool) -> Vec<i64> {
    let v = deref(value);
    assert_eq!(v["kind"], "Sequence", "expected a Sequence, got {v}");
    assert_eq!(v["is_slice"], is_slice, "is_slice of {v}");
    v["elements"]
        .as_array()
        .expect("elements")
        .iter()
        .map(int)
        .collect()
}

/// For each call of `function`, the values of `name` at the steps of
/// that call's own frame (not of the calls it makes), in order.
fn frame_values<'a>(doc: &'a Value, function: &str, name: &str) -> Vec<Vec<&'a Value>> {
    let mut stack: Vec<(bool, Vec<&Value>)> = Vec::new();
    let mut frames = Vec::new();
    for e in events(doc) {
        match e["kind"].as_str() {
            Some("call_entry") => stack.push((e["function"] == function, Vec::new())),
            Some("call_exit") => {
                if let Some((true, values)) = stack.pop() {
                    frames.push(values);
                }
            }
            Some("step") => {
                if let Some((true, values)) = stack.last_mut() {
                    let vars = e["vars"].as_array();
                    values.extend(
                        vars.into_iter()
                            .flatten()
                            .filter(|v| v["varname"] == name)
                            .map(|v| &v["value"]),
                    );
                }
            }
            _ => {}
        }
    }
    frames
}

/// `values` with consecutive repeats removed (a local is recorded at every
/// step while it is in scope).
fn changes(values: Vec<&Value>) -> Vec<&Value> {
    let mut out: Vec<&Value> = Vec::new();
    for v in values {
        if out.last() != Some(&v) {
            out.push(v);
        }
    }
    out
}

// ===========================================================================
// msg! with format arguments
// ===========================================================================

const MSG_FIXTURE: &str = "msg_format_args_test.rs";

/// `msg!("balance: {}", balance)` logs the formatted text: the io_event
/// carries the runtime values substituted into the format string, and the
/// arguments are DWARF locals with those values.
#[test]
fn test_msg_format_args_interpolated() {
    let doc = record_fixture(MSG_FIXTURE, "fixture::process_instruction()");
    let expected = ["balance: 100", "from 100 to 150", "doubled = 300"];
    let logged: Vec<(String, String, String)> = expected
        .iter()
        .map(|t| ("Write".into(), "SolanaMsg".into(), t.to_string()))
        .collect();
    assert_eq!(io_events(&doc), logged, "the program's msg! output");

    // Each msg! line's steps show the arguments it formats as locals, at
    // every step on the line.  One exception, asserted: at opt-level 0 the
    // first step on line 28 comes before line 27 has stored `new_balance`
    // (the lines interleave), so that one step may show the slot's old
    // contents.
    for (line, args) in [
        (26, &[("balance", 100, 0)][..]),
        (28, &[("balance", 100, 0), ("new_balance", 150, 1)][..]),
        (30, &[("doubled", 300, 0)][..]),
    ] {
        let steps: Vec<&Vec<Value>> = fixture_steps(&doc, MSG_FIXTURE)
            .into_iter()
            .filter(|(l, _)| *l == line)
            .map(|(_, vars)| vars)
            .collect();
        assert!(!steps.is_empty(), "no step at the msg! on line {line}");
        for (name, value, before_store) in args {
            let values: Vec<i64> = steps
                .iter()
                .map(|vars| {
                    let var = vars
                        .iter()
                        .find(|v| v["varname"] == *name)
                        .unwrap_or_else(|| panic!("no `{name}` at line {line}: {vars:?}"));
                    int(&var["value"])
                })
                .collect();
            let first = values
                .iter()
                .position(|v| v == value)
                .unwrap_or(values.len());
            assert!(
                first <= *before_store && values[first..].iter().all(|v| v == value),
                "`{name}` at line {line}: {values:?}"
            );
            assert!(
                first < values.len(),
                "`{name}` never {value} at line {line}"
            );
        }
    }
    assert_eq!(int(last_value(&doc, MSG_FIXTURE, "delta")), 50);

    // The formatted message reaches `sol_log` as a `&str` local holding
    // the same text.
    let messages: Vec<String> = changes(values_of(&doc, MSG_FIXTURE, "message"))
        .into_iter()
        .map(|v| {
            assert_eq!(v["kind"], "String", "`message: &str` as a String, got {v}");
            v["text"].as_str().unwrap_or("").to_string()
        })
        .collect();
    assert_eq!(messages, expected, "`message` in sol_log");
}

// ===========================================================================
// sol_log_data / sol_log_compute_units
// ===========================================================================

const LOG_FIXTURE: &str = "sol_log_data_compute_test.rs";

/// `sol_log_data(&[b"event", &42u64.to_le_bytes()])` is a `TraceLogEvent`
/// tagged `SolanaLogData` carrying each field base64-encoded, as the
/// runtime's `Program data:` log line does, while `msg!` stays a `Write`
/// tagged `SolanaMsg`.  The fields are also the `fields: &[&[u8]]` local
/// of the logging function, a sequence of byte sequences.
#[test]
fn test_sol_log_data_distinct_from_msg() {
    let doc = record_fixture(LOG_FIXTURE, "fixture::process_instruction()");
    let io = io_events(&doc);
    let msg = (
        "Write".to_string(),
        "SolanaMsg".to_string(),
        "about to log binary event".to_string(),
    );
    // base64("event") and base64(42u64 little-endian).
    let data = (
        "TraceLogEvent".to_string(),
        "SolanaLogData".to_string(),
        "data:ZXZlbnQ= KgAAAAAAAAA=".to_string(),
    );
    assert_eq!(io.first(), Some(&msg), "msg! first, as a Write: {io:?}");
    assert_eq!(
        io.get(1),
        Some(&data),
        "sol_log_data second, as its own event: {io:?}"
    );
    assert_eq!(
        io.iter().filter(|e| e.1 == "SolanaMsg").count(),
        1,
        "only msg! is SolanaMsg output: {io:?}"
    );

    let fields = deref(last_value(&doc, LOG_FIXTURE, "fields"));
    assert_eq!(
        fields["kind"], "Sequence",
        "`fields: &[&[u8]]`, got {fields}"
    );
    let fields: Vec<Vec<i64>> = fields["elements"]
        .as_array()
        .unwrap()
        .iter()
        .map(|f| ints(f, true))
        .collect();
    assert_eq!(
        fields,
        vec![b"event".iter().map(|b| *b as i64).collect(), {
            let mut v = vec![42];
            v.extend([0; 7]);
            v
        }],
        "the logged fields"
    );
}

/// `sol_log_compute_units()` is a `TraceLogEvent` tagged `SolanaCompute`
/// whose text is `compute_units_remaining=<n>`, `n` the units the VM had
/// left when the syscall ran.
#[test]
fn test_sol_log_compute_units_metadata() {
    let doc = record_fixture(LOG_FIXTURE, "fixture::process_instruction()");
    let io = io_events(&doc);
    let compute: Vec<&(String, String, String)> =
        io.iter().filter(|e| e.1 == "SolanaCompute").collect();
    assert_eq!(compute.len(), 1, "one compute-units report: {io:?}");
    let (kind, _, text) = compute[0];
    assert_eq!(
        kind, "TraceLogEvent",
        "a metadata event, not program output"
    );
    let remaining: u64 = text
        .strip_prefix("compute_units_remaining=")
        .unwrap_or_else(|| panic!("`compute_units_remaining=<n>`, got {text:?}"))
        .parse()
        .unwrap_or_else(|e| panic!("remaining units must be an integer in {text:?}: {e}"));
    // The recorder runs the program with 1M units; it has spent some.
    assert!(
        remaining > 0 && remaining < 1_000_000,
        "remaining = {remaining}"
    );
    assert_eq!(
        io.last().map(|e| e.1.as_str()),
        Some("SolanaCompute"),
        "logged last: {io:?}"
    );
}

// ===========================================================================
// Iterator adaptors with closures
// ===========================================================================

const CLOSURES_FIXTURE: &str = "iterator_closures_test.rs";

/// The `filter(|a| a.is_signer)` and `map(|a| a.lamports())` closures are
/// one-line functions.  Each call of each closure is a frame with a step
/// at the closure's line, where its argument `a` is a readable local.
#[test]
fn test_iterator_closures_step_events_inside_lambda() {
    let doc = record_fixture(
        CLOSURES_FIXTURE,
        "fixture::process_instruction(&[\
         fixture::AccountInfo { is_signer: true, lamports_value: 10 }, \
         fixture::AccountInfo { is_signer: false, lamports_value: 20 }, \
         fixture::AccountInfo { is_signer: true, lamports_value: 30 }])",
    );
    // For each closure frame: the lines of its own steps and `a` at each.
    let mut stack: Vec<(String, Vec<u64>, Vec<Value>)> = Vec::new();
    let mut closure_calls: Vec<(Vec<u64>, Vec<Value>)> = Vec::new();
    for e in events(&doc) {
        match e["kind"].as_str() {
            Some("call_entry") => stack.push((
                e["function"].as_str().unwrap_or("").to_string(),
                vec![],
                vec![],
            )),
            Some("call_exit") => {
                let (name, lines, a) = stack.pop().expect("a call_exit without its call_entry");
                if name.starts_with("{closure") {
                    closure_calls.push((lines, a));
                }
            }
            Some("step")
                if e["path"]
                    .as_str()
                    .is_some_and(|p| basename(p) == CLOSURES_FIXTURE) =>
            {
                if let Some((_, lines, a)) = stack.last_mut() {
                    lines.push(e["line"].as_u64().unwrap());
                    if let Some(v) = e["vars"].as_array().and_then(|vars| {
                        vars.iter()
                            .find(|v| v["varname"] == "a")
                            .map(|v| v["value"].clone())
                    }) {
                        a.push(v);
                    }
                }
            }
            _ => {}
        }
    }
    let on_line = |line: u64| -> Vec<Value> {
        closure_calls
            .iter()
            .filter(|(lines, _)| lines.contains(&line))
            .map(|(lines, a)| {
                assert!(lines.iter().all(|l| *l == line), "closure steps {lines:?}");
                // `a` is readable at every step of the call, never a value
                // left in its stack slot by the previous call.
                assert_eq!(a.len(), lines.len(), "`a` at each step at {line}");
                assert!(a.windows(2).all(|w| w[0] == w[1]), "`a` changed: {a:?}");
                deref(&a[0]).clone()
            })
            .collect()
    };
    let field = |account: &Value, index: usize| account["field_values"][index].clone();

    let filtered = on_line(43);
    assert_eq!(filtered.len(), 3, "one filter-closure frame per account");
    let signers: Vec<bool> = filtered
        .iter()
        .map(|a| field(a, 0)["b"].as_bool().unwrap())
        .collect();
    assert_eq!(
        signers,
        [true, false, true],
        "`a.is_signer` in each filter call"
    );

    let mapped = on_line(50);
    assert_eq!(mapped.len(), 3, "one map-closure frame per account");
    let lamports: Vec<i64> = mapped.iter().map(|a| int(&field(a, 1))).collect();
    assert_eq!(
        lamports,
        [10, 20, 30],
        "`a.lamports_value` in each map call"
    );

    // The adaptor chain's calls are balanced: each closure frame (and
    // every other frame opened inside the program) returned.
    assert!(
        stack
            .iter()
            .all(|(name, _, _)| name == "<toplevel>" || name == "entrypoint"),
        "frames left open: {:?}",
        stack.iter().map(|(name, _, _)| name).collect::<Vec<_>>()
    );
    assert_eq!(int(last_value(&doc, CLOSURES_FIXTURE, "signer_count")), 2);
    assert_eq!(
        int(last_value(&doc, CLOSURES_FIXTURE, "total_lamports")),
        60
    );
}

// ===========================================================================
// Instruction-enum dispatch
// ===========================================================================

const ENUM_FIXTURE: &str = "instruction_enum_dispatch_test.rs";

/// Decoding `[0, 500 LE]`, `[1, 7 LE]` and `[2, ..]` yields the
/// `MyInstruction` local as a `Variant` of each arm, `Init { lamports: 500
/// }`, `Update { delta: 7 }` and `Close`, and the dispatch enters the
/// matching handler.
#[test]
fn test_instruction_enum_dispatch_variant_kinds_present() {
    let doc = record_fixture(ENUM_FIXTURE, "fixture::dispatch_each_variant()");
    // One value per `dispatch` call: `instruction` holds that call's
    // variant at every step it is shown (never the previous call's).
    let per_call = |name: &str| -> Vec<&Value> {
        frame_values(&doc, "dispatch", name)
            .into_iter()
            .map(|values| {
                let last = *values
                    .last()
                    .unwrap_or_else(|| panic!("no `{name}` in dispatch"));
                assert!(
                    values.iter().all(|v| *v == last),
                    "`{name}` changed: {values:?}"
                );
                last
            })
            .collect()
    };
    let instructions = per_call("instruction");
    let variants: Vec<(&str, &Value)> = instructions
        .iter()
        .map(|v| {
            assert_eq!(
                v["kind"], "Variant",
                "`instruction: MyInstruction`, got {v}"
            );
            assert_eq!(type_name(&doc, v), "MyInstruction");
            (v["discriminator"].as_str().unwrap(), &v["contents"])
        })
        .collect();
    let names: Vec<&str> = variants.iter().map(|(n, _)| *n).collect();
    assert_eq!(names, ["Init", "Update", "Close"], "{instructions:?}");
    assert_eq!(variants[0].1["kind"], "Struct");
    assert_eq!(
        int(&variants[0].1["field_values"][0]),
        500,
        "Init {{ lamports }}"
    );
    assert_eq!(
        int(&variants[1].1["field_values"][0]),
        7,
        "Update {{ delta }}"
    );
    assert_eq!(
        variants[2].1["field_values"],
        serde_json::json!([]),
        "Close has no fields"
    );

    let handlers: Vec<String> = call_sequence(&doc)
        .into_iter()
        .filter(|f| f.starts_with("handle_"))
        .collect();
    assert_eq!(handlers, ["handle_init", "handle_update", "handle_close"]);
    let results: Vec<i64> = per_call("result").into_iter().map(int).collect();
    assert_eq!(results, [501, 107, 0], "each handler's result");
}

// ===========================================================================
// PDA derivation
// ===========================================================================

const PDA_FIXTURE: &str = "pda_derivation_test.rs";

/// Base58 of `[0u8; 32]`, `[1u8; 32]`, `[2u8; 32]` and `[7u8; 32]`,
/// computed independently of the recorder's encoder.
const ZERO_KEY: &str = "11111111111111111111111111111111";
const ONES_KEY: &str = "4vJ9JU1bJJE96FWSJKvHsmmFADCg4gpZQff4P3bkLKi";
const TWOS_KEY: &str = "8qbHbw2BbbTHBW1sbeqakYXVKRQM8Ne7pLK7m6CVfeR";
const SEVENS_KEY: &str = "US517G5965aydkZ46HS38QLi7UQiSojurfbQfKCELFx";

/// `find_program_address(&[b"vault", user.as_ref()], program_id)` is a
/// call/return pair whose `seeds` parameter is a slice of byte slices;
/// the bump byte is an `Int` and the returned address (and every other
/// `Pubkey`) a base58 `String`.
#[test]
fn test_pda_derivation_test_seeds_and_bump_recorded() {
    let doc = record_fixture(
        PDA_FIXTURE,
        "fixture::derive_vault_pda(&fixture::Pubkey::new_from_array([1u8; 32]), \
         &fixture::Pubkey::new_from_array([2u8; 32]))",
    );
    let calls: Vec<(String, String)> = events(&doc)
        .iter()
        .filter(|e| e["kind"] == "call_entry" || e["kind"] == "call_exit")
        .map(|e| {
            (
                e["kind"].as_str().unwrap().to_string(),
                e["function"].as_str().unwrap_or("").to_string(),
            )
        })
        .filter(|(_, f)| f.ends_with("_program_address"))
        .collect();
    let pair = |f: &str| {
        [
            ("call_entry".to_string(), f.to_string()),
            ("call_exit".to_string(), f.to_string()),
        ]
    };
    let expected: Vec<(String, String)> = pair("find_program_address")
        .into_iter()
        .chain(pair("create_program_address"))
        .collect();
    assert_eq!(calls, expected, "call/return pairs");

    let vault: Vec<i64> = b"vault".iter().map(|b| *b as i64).collect();
    let user = vec![1i64; 32];
    // The parameter `seeds: &[&[u8]]` (the local array `seeds: [i64; 3]`
    // of derive_vault_pda shares the name).
    let seed_lists: Vec<Vec<Vec<i64>>> = changes(values_of(&doc, PDA_FIXTURE, "seeds"))
        .into_iter()
        .filter(|v| v["is_slice"] == true)
        .map(|v| {
            v["elements"]
                .as_array()
                .unwrap()
                .iter()
                .map(|s| ints(s, true))
                .collect()
        })
        .collect();
    assert_eq!(
        seed_lists,
        [
            vec![vault.clone(), user.clone()],
            vec![vault.clone(), user.clone(), vec![253]]
        ],
        "the seeds of find_program_address, then create_program_address"
    );
    let local_seeds = values_of(&doc, PDA_FIXTURE, "seeds")
        .into_iter()
        .find(|v| v["is_slice"] == false)
        .expect("the `seeds: [i64; 3]` local");
    assert_eq!(ints(local_seeds, false), [1, 2, 3]);

    let bump = last_value(&doc, PDA_FIXTURE, "bump");
    assert_eq!(bump["kind"], "Int");
    assert_eq!(int(bump), 253);
    assert_eq!(
        ints(last_value(&doc, PDA_FIXTURE, "bump_seed"), false),
        [253]
    );
    let verify = deref(last_value(&doc, PDA_FIXTURE, "verify_seeds"));
    let verify: Vec<Vec<i64>> = verify["elements"]
        .as_array()
        .unwrap()
        .iter()
        .map(|s| ints(s, true))
        .collect();
    let key = |v: &Value| {
        let v = deref(v);
        assert_eq!(v["kind"], "String", "a Pubkey as base58, got {v}");
        assert_eq!(type_name(&doc, v), "Pubkey");
        v["text"].as_str().unwrap().to_string()
    };
    // `[7u8; 32]`, what find_program_address returns; the caller's `user` and
    // `program_id` are `[1u8; 32]` and `[2u8; 32]`.
    assert_eq!(key(last_value(&doc, PDA_FIXTURE, "pda")), SEVENS_KEY);
    assert_eq!(key(last_value(&doc, PDA_FIXTURE, "user")), ONES_KEY);
    assert_eq!(key(last_value(&doc, PDA_FIXTURE, "program_id")), TWOS_KEY);
    assert_eq!(
        verify,
        [vault, user, vec![253]],
        "`verify_seeds: [&[u8]; 3]`"
    );
}

/// Code `#[derive]` generates is located on the attribute's line, and its
/// per-field work on the field: the derived `PartialEq::eq` of `Pubkey`
/// (`#[derive(.., PartialEq, Eq)]` on line 24, its one field on line 25)
/// steps on lines 24 and 25, where a debugger stops when stepping into it.
#[test]
fn test_derive_generated_code_steps_on_attribute_line() {
    let doc = record_fixture(
        PDA_FIXTURE,
        "fixture::keys_match(&fixture::Pubkey::new_from_array([1u8; 32]), \
         &fixture::Pubkey::new_from_array([1u8; 32]))",
    );
    let mut stack: Vec<&str> = Vec::new();
    let mut eq_lines = Vec::new();
    for e in events(&doc) {
        match e["kind"].as_str() {
            Some("call_entry") => stack.push(e["function"].as_str().unwrap_or("")),
            Some("call_exit") => {
                stack.pop().expect("a call_exit without its call_entry");
            }
            Some("step") if stack.last() == Some(&"eq") => {
                let path = e["path"].as_str().unwrap_or("");
                eq_lines.push((basename(path).to_string(), e["line"].as_u64().unwrap()));
            }
            _ => {}
        }
    }
    eq_lines.dedup();
    assert!(!eq_lines.is_empty(), "the derived eq is a frame with steps");
    let lines: Vec<u64> = eq_lines.iter().map(|(_, line)| *line).collect();
    assert!(
        eq_lines.iter().all(|(file, _)| file == PDA_FIXTURE) && lines.contains(&24),
        "derived eq steps on the #[derive] line 24, got {eq_lines:?}"
    );
    assert!(
        lines.iter().all(|line| *line == 24 || *line == 25),
        "derived eq steps only on the attribute and field lines, got {eq_lines:?}"
    );
    let result = events(&doc)
        .iter()
        .find(|e| e["kind"] == "call_exit" && e["function"] == "keys_match")
        .map(|e| &e["return_value"])
        .expect("keys_match returns");
    assert_eq!(result["kind"], "Bool");
    assert_eq!(result["b"], true, "equal keys");
}

// ===========================================================================
// Sysvar structs
// ===========================================================================

const SYSVAR_FIXTURE: &str = "sysvar_clock_rent_test.rs";

/// The `Clock` and `Rent` locals are `Struct`s of their declared type with
/// their canonical fields' values, in declaration order.
#[test]
fn test_sysvar_clock_rent_test_struct_decoding() {
    let doc = record_fixture(SYSVAR_FIXTURE, "fixture::process_instruction()");
    // Field values in declaration order: `Clock { unix_timestamp, slot,
    // epoch }` and `Rent { lamports_per_byte_year, exemption_threshold }`.
    for (local, ty, values) in [
        ("clock", "Clock", &[1_700_000_000i64, 200_000_000, 500][..]),
        ("rent", "Rent", &[3480, 2][..]),
    ] {
        let v = last_value(&doc, SYSVAR_FIXTURE, local);
        assert_eq!(v["kind"], "Struct", "`{local}`, got {v}");
        assert_eq!(type_name(&doc, v), ty);
        let got: Vec<i64> = v["field_values"]
            .as_array()
            .unwrap()
            .iter()
            .map(int)
            .collect();
        assert_eq!(got, values, "field values of `{local}`");
    }
    assert_eq!(
        int(last_value(&doc, SYSVAR_FIXTURE, "unix_timestamp")),
        1_700_000_000
    );
    assert_eq!(
        int(last_value(&doc, SYSVAR_FIXTURE, "lamports_per_byte_year")),
        3480
    );
}

// ===========================================================================
// Nested structs with non-integer fields
// ===========================================================================

const NESTED_FIXTURE: &str = "nested_struct_test.rs";

/// `Outer { inner: Inner { count: 7, label: "hi" }, items: vec![1, 2, 3],
/// owner: Pubkey::default() }`: the nested struct is a `Struct`, the
/// `&str` a `String`, the `Vec` a `Sequence` and the `Pubkey` a `String`
/// of its base58 text.
#[test]
fn test_nested_struct_test_full_field_decoding() {
    let doc = record_fixture(NESTED_FIXTURE, "fixture::process_instruction()");
    let outer = last_value(&doc, NESTED_FIXTURE, "outer");
    assert_eq!(outer["kind"], "Struct", "`outer`, got {outer}");
    assert_eq!(type_name(&doc, outer), "Outer");
    let [inner, items, owner] = [0, 1, 2].map(|i| &outer["field_values"][i]);

    assert_eq!(inner["kind"], "Struct");
    assert_eq!(type_name(&doc, inner), "Inner");
    assert_eq!(int(&inner["field_values"][0]), 7);
    let label = &inner["field_values"][1];
    assert_eq!(label["kind"], "String", "`label: &str`, got {label}");
    assert_eq!(label["text"], "hi");

    assert_eq!(ints(items, false), [1, 2, 3], "`items: Vec<u64>`");

    // A `Pubkey` is its base58 text, as the chain shows it.
    assert_eq!(owner["kind"], "String", "`owner: Pubkey`, got {owner}");
    assert_eq!(type_name(&doc, owner), "Pubkey");
    assert_eq!(owner["text"], ZERO_KEY, "Pubkey::default()");
}

// ===========================================================================
// Borrowed account data and instruction-data slices
// ===========================================================================

const BORROW_FIXTURE: &str = "memory_borrow_test.rs";

/// `try_borrow_data().unwrap()` and `&instruction_data[..32]` /
/// `[32..]` are `Sequence` slices of the bytes they borrow, the account's
/// `Vec<u8>` is a `Sequence`, and `from_le_bytes_u64` is a call/return
/// pair whose result is the decoded count.
#[test]
fn test_memory_borrow_slice_decoding() {
    let doc = record_fixture(
        BORROW_FIXTURE,
        "fixture::process_instruction(\
         &fixture::AccountInfo { data: vec![8, 0, 0, 0, 0, 0, 0, 0, 99] }, &[5u8; 40])",
    );
    let account_data = [8, 0, 0, 0, 0, 0, 0, 0, 99];
    assert_eq!(
        ints(last_value(&doc, BORROW_FIXTURE, "data"), true),
        account_data
    );
    assert_eq!(
        ints(last_value(&doc, BORROW_FIXTURE, "instruction_data"), true),
        vec![5; 40]
    );
    assert_eq!(
        ints(last_value(&doc, BORROW_FIXTURE, "prefix"), true),
        vec![5; 32]
    );
    assert_eq!(
        ints(last_value(&doc, BORROW_FIXTURE, "rest"), true),
        vec![5; 8]
    );

    let account = deref(last_value(&doc, BORROW_FIXTURE, "account"));
    assert_eq!(type_name(&doc, account), "AccountInfo");
    assert_eq!(
        ints(&account["field_values"][0], false),
        account_data,
        "`data: Vec<u8>`"
    );

    let calls: Vec<String> = events(&doc)
        .iter()
        .filter(|e| e["function"] == "from_le_bytes_u64")
        .map(|e| e["kind"].as_str().unwrap().to_string())
        .filter(|kind| kind.starts_with("call_"))
        .collect();
    let returned = events(&doc)
        .iter()
        .find(|e| e["kind"] == "call_exit" && e["function"] == "from_le_bytes_u64")
        .map(|e| &e["return_value"])
        .expect("from_le_bytes_u64 returns");
    assert_eq!(int(returned), 8, "the parsed integer is the return value");
    assert_eq!(
        calls,
        ["call_entry", "call_exit"],
        "from_le_bytes_u64 call/return"
    );
    assert_eq!(int(last_value(&doc, BORROW_FIXTURE, "count")), 8);
}

// ===========================================================================
// Compute units, against the on-chain runtime
// ===========================================================================

const COMPUTE_FIXTURE: &str = "compute_units_test.rs";

/// The units `record` gives a program (`src/main.rs`).
const RECORDER_BUDGET: u64 = 1_000_000;

/// Run `elf` as a program in LiteSVM, which executes it in agave's own
/// runtime (its VM, syscalls and cost table), and return the units each
/// `sol_log_compute_units` call reported left, with the instruction's
/// compute-unit limit.  Agave is the reference here, not a mock: what it
/// reports is what the program would see on chain.
fn agave_compute_reports(elf: &[u8]) -> (Vec<u64>, u64, Vec<String>) {
    use litesvm::LiteSVM;
    use solana_message::{Address, Instruction, Message};
    use solana_transaction::Transaction;

    let mut svm = LiteSVM::new().with_sigverify(false);
    let program = Address::new_from_array([0x11; 32]);
    let payer = Address::new_from_array([0x22; 32]);
    svm.add_program(program, elf)
        .unwrap_or_else(|e| panic!("LiteSVM rejects the program: {e:?}"));
    svm.airdrop(&payer, 1_000_000_000)
        .unwrap_or_else(|e| panic!("airdrop: {e:?}"));
    let ix = Instruction {
        program_id: program,
        accounts: vec![],
        data: vec![],
    };
    let message = Message::new_with_blockhash(&[ix], Some(&payer), &svm.latest_blockhash());
    let logs = match svm.send_transaction(Transaction::new_unsigned(message)) {
        Ok(meta) => meta.logs,
        Err(failed) => panic!(
            "the program fails in agave: {:?}\n{:#?}",
            failed.err, failed.meta.logs
        ),
    };
    let remaining: Vec<u64> = logs
        .iter()
        .filter_map(|l| l.strip_prefix("Program consumption: "))
        .map(|l| {
            l.strip_suffix(" units remaining")
                .and_then(|n| n.parse().ok())
                .unwrap_or_else(|| panic!("unexpected consumption line {l:?}"))
        })
        .collect();
    // "Program <id> consumed <used> of <limit> compute units"
    let limit = logs
        .iter()
        .find_map(|l| {
            let rest = l.split_once(" consumed ")?.1;
            let (_, limit) = rest.split_once(" of ")?;
            limit.strip_suffix(" compute units")?.parse().ok()
        })
        .unwrap_or_else(|| panic!("no `consumed .. of ..` line in {logs:#?}"));
    (remaining, limit, logs)
}

/// Between two `sol_log_compute_units()` reports the fixture calls
/// `sol_log_`, `sol_log_64_`, `sol_log_pubkey`, all four mem ops,
/// `sol_sha256` and `sol_log_data`, each sized so its per-byte charge
/// counts.  The recorder must charge every one of them as agave does: the
/// units each report says were spent so far (budget minus remaining) equal
/// agave's for the same ELF, instruction for instruction and syscall for
/// syscall.  What the program logged matches agave's log lines, and
/// `sol_memcmp_` stores the difference of the first unequal bytes, as
/// agave does (9 - 3 here), not just its sign.
#[test]
fn test_compute_units_match_agave_cost_table() {
    let (doc, elf) = record_fixture_with_elf(COMPUTE_FIXTURE, "fixture::spend_and_report()");
    let ours: Vec<u64> = io_events(&doc)
        .iter()
        .filter(|e| e.1 == "SolanaCompute")
        .map(|e| {
            e.2.strip_prefix("compute_units_remaining=")
                .and_then(|n| n.parse().ok())
                .unwrap_or_else(|| panic!("`compute_units_remaining=<n>`, got {:?}", e.2))
        })
        .collect();
    let (theirs, limit, logs) = agave_compute_reports(&elf);
    assert_eq!(theirs.len(), 2, "agave reports twice: {logs:#?}");
    assert_eq!(ours.len(), 2, "the recorder reports twice: {ours:?}");
    let spent_ours: Vec<u64> = ours.iter().map(|r| RECORDER_BUDGET - r).collect();
    let spent_agave: Vec<u64> = theirs.iter().map(|r| limit - r).collect();
    assert_eq!(
        spent_ours, spent_agave,
        "units spent at each report, recorder vs agave (agave logs: {logs:#?})"
    );
    // The count itself, for this fixture as the pinned platform tools
    // compile it (opt-level 0): 104 units before the first report, 4771
    // by the second.  The syscalls between the reports cost most of that
    // (2500 for the hashed 5000-byte slice alone), so the comparison is
    // not between two near-empty meters.
    assert_eq!(
        ours,
        [RECORDER_BUDGET - 104, RECORDER_BUDGET - 4771],
        "remaining units at each report"
    );

    // What the program logged is what agave logged: `msg`-style lines
    // (`sol_log_`, `sol_log_64_`'s five hex values, `sol_log_pubkey`'s
    // base58 key) and the `sol_log_data` fields, which carry the
    // `sol_sha256` digest, so the digest is agave's too.
    let io = io_events(&doc);
    let our_logs: Vec<String> = io
        .iter()
        .filter_map(|(_, tag, text)| match tag.as_str() {
            "SolanaMsg" => Some(format!("Program log: {text}")),
            "SolanaLogData" => text
                .strip_prefix("data:")
                .map(|d| format!("Program data: {d}")),
            _ => None,
        })
        .collect();
    let agave_logs: Vec<String> = logs
        .iter()
        .filter(|l| l.starts_with("Program log: ") || l.starts_with("Program data: "))
        .cloned()
        .collect();
    assert_eq!(our_logs.len(), 4, "four logs: {io:?}");
    assert_eq!(our_logs, agave_logs, "logged output, recorder vs agave");

    let order: Vec<i64> = changes(values_of(&doc, COMPUTE_FIXTURE, "order"))
        .into_iter()
        .map(int)
        .collect();
    assert_eq!(
        order.last(),
        Some(&6),
        "sol_memcmp_ result, as agave stores it"
    );
}

// ===========================================================================
// Real SDK crates: CPI, SPL Token, Anchor
// ===========================================================================

/// The steps of the crate's own `src/lib.rs` (ct-print strips paths to
/// basenames, so match the crate directory too when it is kept).
fn sdk_steps<'a>(doc: &'a Value, function: &str) -> Vec<&'a Value> {
    events(doc)
        .iter()
        .filter(|e| e["kind"] == "step" && e["function"] == function)
        .filter(|e| e["path"].as_str().is_some_and(|p| basename(p) == "lib.rs"))
        .collect()
}

/// The last value `name` had at a step of `function` in the crate.
fn sdk_last_value<'a>(doc: &'a Value, function: &str, name: &str) -> (&'a Value, String) {
    sdk_steps(doc, function)
        .into_iter()
        .rev()
        .find_map(|step| {
            step["vars"]
                .as_array()?
                .iter()
                .find(|v| v["varname"] == name)
                .map(|v| {
                    (
                        &v["value"],
                        v["type_name"].as_str().unwrap_or("").to_string(),
                    )
                })
        })
        .unwrap_or_else(|| panic!("no `{name}` recorded in {function}"))
}

/// The `SolanaCpi` events: what the program asked to invoke.
fn cpi_events(doc: &Value) -> Vec<String> {
    io_events(doc)
        .into_iter()
        .filter(|(kind, tag, _)| kind == "TraceLogEvent" && tag == "SolanaCpi")
        .map(|(_, _, text)| text)
        .collect()
}

fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

/// `solana_program::program::invoke_signed` of the System Program's
/// `CreateAccount` (`solana_system_interface`), signed by the
/// `find_program_address` PDA of `[b"vault", payer]`.  The invocation is a
/// `TraceLogEvent` tagged `SolanaCpi` naming the System Program, the payer
/// and the PDA as signing writable accounts, and the instruction data:
/// the `CreateAccount` discriminator (0, a little-endian u32), then
/// lamports, space and owner.  The PDA and its bump are typed locals with
/// the values agave's derivation gives.  `record` does not run the callee
/// (no ledger), so the program stops at the invocation, which is the last
/// event of the trace.
#[test]
fn test_cpi_invoke_signed_real_sdk() {
    let doc = record_sdk_crate("cpi_invoke_signed");
    let program_id = solana_address::Address::new_from_array([7; 32]);
    let payer = [1u8; 32];
    let (pda, bump) =
        solana_address::Address::find_program_address(&[b"vault", &payer], &program_id);
    let pda_text = pda.to_string();

    let (value, ty) = sdk_last_value(&doc, "process_instruction", "bump");
    assert_eq!(ty, "u8", "bump's type");
    assert_eq!(int(value), i64::from(bump), "the PDA bump");
    let (value, ty) = sdk_last_value(&doc, "process_instruction", "pda");
    assert_eq!(ty, "Address", "pda's type");
    assert_eq!(value["text"], pda_text.as_str(), "the PDA, base58");

    let mut data = vec![0u8, 0, 0, 0]; // SystemInstruction::CreateAccount
    data.extend(1_000_000u64.to_le_bytes());
    data.extend(64u64.to_le_bytes());
    data.extend([7u8; 32]);
    let expected = format!(
        "program=11111111111111111111111111111111 accounts=[{}:signer:writable,\
         {pda_text}:signer:writable] data={} signer_seeds=1",
        ONES_KEY,
        hex(&data)
    );
    assert_eq!(cpi_events(&doc), [expected], "the CPI");
    let io = io_events(&doc);
    assert_eq!(
        io.last().map(|e| e.1.as_str()),
        Some("SolanaCpi"),
        "the invocation ends the recording: {io:?}"
    );
    // The recorder does not pretend the callee succeeded: the program
    // never reaches the `Ok(())` after `invoke_signed` (line 29).
    let lines: Vec<u64> = sdk_steps(&doc, "process_instruction")
        .into_iter()
        .map(|s| s["line"].as_u64().unwrap())
        .collect();
    assert!(lines.contains(&28), "steps on invoke_signed: {lines:?}");
    assert!(!lines.contains(&29), "no step after the CPI: {lines:?}");
}

/// `spl_token::instruction::transfer(.., amount)` sent with
/// `solana_program::program::invoke`: a `SolanaCpi` event naming the token
/// program, source and destination writable, the authority signing, and
/// the instruction data `[3, amount as u64 LE]` (3 is `Transfer`).
/// `amount` is a `u64` local.
#[test]
fn test_spl_token_transfer_real_sdk() {
    let doc = record_sdk_crate("spl_token_transfer");
    let (value, ty) = sdk_last_value(&doc, "process_instruction", "amount");
    assert_eq!(ty, "u64", "amount's type");
    assert_eq!(int(value), 1_000, "amount");

    let mut data = vec![3u8]; // TokenInstruction::Transfer
    data.extend(1_000u64.to_le_bytes());
    let authority = solana_address::Address::new_from_array([3; 32]).to_string();
    let expected = format!(
        "program=TokenkegQfeZyiNwAJbNbGKPFXCWuBvf9Ss623VQ5DA accounts=[{ONES_KEY}:writable,\
         {TWOS_KEY}:writable,{authority}:signer] data={} signer_seeds=0",
        hex(&data)
    );
    assert_eq!(cpi_events(&doc), [expected], "the CPI");
    let io = io_events(&doc);
    assert_eq!(
        io.first().map(|e| e.2.as_str()),
        Some("transferring 1000 tokens"),
        "msg! before the CPI: {io:?}"
    );
}

/// An Anchor program (`anchor-lang`) dispatching `initialize` through the
/// framework's generated code: `entry`, `try_entry`, `dispatch`, then the
/// `#[program]` shim, which is also named `initialize` and steps on the
/// `#[program]` line (15), calls the user's handler.  The handler is its
/// own call, named `initialize`, stepping on its body lines (20-23), with
/// `ctx: Context<Initialize>` a typed `Struct` local whose first field is
/// the program id, and `value` the instruction argument (42).  Anchor logs
/// the instruction name, the handler its `msg!`, and the program returns.
#[test]
fn test_anchor_program_real_sdk() {
    let doc = record_sdk_crate("anchor_program");
    let calls: Vec<&Value> = events(&doc)
        .iter()
        .filter(|e| e["kind"] == "call_entry" && e["function"] == "initialize")
        .collect();
    assert_eq!(calls.len(), 2, "the shim and the handler: {calls:?}");
    let depth = |c: &Value| c["depth"].as_u64().unwrap();
    assert_eq!(
        depth(calls[1]),
        depth(calls[0]) + 1,
        "the shim calls the handler"
    );
    let lines_at = |d: u64| -> std::collections::BTreeSet<u64> {
        sdk_steps(&doc, "initialize")
            .into_iter()
            .filter(|s| s["depth"].as_u64() == Some(d))
            .map(|s| s["line"].as_u64().unwrap())
            .collect()
    };
    let handler = lines_at(depth(calls[1]));
    for line in 20..=23 {
        assert!(
            handler.contains(&line),
            "handler steps on {line}: {handler:?}"
        );
    }
    let shim = lines_at(depth(calls[0]));
    assert!(shim.contains(&15), "the shim steps on #[program]: {shim:?}");
    assert!(
        shim.iter().all(|l| !(20..=23).contains(l)),
        "the shim never steps in the handler's body: {shim:?}"
    );

    let (ctx, ty) = sdk_last_value(&doc, "initialize", "ctx");
    assert_eq!(ty, "Context<anchor_program::Initialize>", "ctx's type");
    assert_eq!(ctx["kind"], "Struct", "ctx is a Struct: {ctx}");
    assert_eq!(
        deref(&ctx["field_values"][0])["text"],
        "Fg6PaFpoGXkYsidMpWTK6W2BeZ7FEfcYkg476zPFsLnS",
        "Context::program_id: {ctx}"
    );
    let (value, ty) = sdk_last_value(&doc, "initialize", "value");
    assert_eq!((int(value), ty.as_str()), (42, "u64"), "value");

    let logs: Vec<String> = io_events(&doc)
        .into_iter()
        .filter(|e| e.1 == "SolanaMsg")
        .map(|e| e.2)
        .collect();
    assert_eq!(logs, ["Instruction: Initialize", "initialized with 42"]);
    assert!(cpi_events(&doc).is_empty(), "no CPI");
}

/// Spec-correct companion of [`test_cpi_invoke_signed_real_sdk`]: the CPI
/// is a call that returns, so `process_instruction` goes on to its
/// `Ok(())` (line 29) after `invoke_signed`.  `record` runs one program
/// with no ledger and cannot run the System Program, so the recording
/// stops at the invocation.
#[test]
#[ignore = "gap: `record` does not execute CPI callees, so the invocation never returns"]
fn test_cpi_invoke_signed_real_sdk_cpi_returns() {
    let doc = record_sdk_crate("cpi_invoke_signed");
    let lines: Vec<u64> = sdk_steps(&doc, "process_instruction")
        .into_iter()
        .map(|s| s["line"].as_u64().unwrap())
        .collect();
    assert!(
        lines.contains(&29),
        "process_instruction resumes after invoke_signed: {lines:?}"
    );
}

/// Spec-correct companion of [`test_spl_token_transfer_real_sdk`]: the
/// token program's own source (`spl-token`'s `process_transfer`) appears
/// in the trace under the CPI.  SPL Token is a separate ELF: the recorder
/// would have to execute it and load its DWARF.
#[test]
#[ignore = "gap: the CPI callee (a separate ELF) is neither executed nor source-mapped"]
fn test_spl_token_transfer_real_sdk_callee_source_mapped() {
    let doc = record_sdk_crate("spl_token_transfer");
    assert!(
        events(&doc)
            .iter()
            .any(|e| e["kind"] == "call_entry" && e["function"] == "process_transfer"),
        "spl-token's process_transfer is a call in the trace"
    );
}
