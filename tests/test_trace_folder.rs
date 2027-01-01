//! The folder of a transaction's trace is named by its signature. Every way to a
//! trace is here, with what is a signature and what is none.

mod support;

use std::path::Path;
use std::process::{Command, Stdio};

use codetracer_solana_recorder::onchain::bundle::ReplayBundle;
use codetracer_solana_recorder::onchain::ctfs::{TraceOptions, write_transaction_trace};
use codetracer_solana_recorder::onchain::engine::{Replay, TxOutcome};
use codetracer_solana_recorder::onchain::{
    Summary, replay_bundle, replay_bundle_file, replay_stream, replay_stream_without_recording,
    run_transaction,
};
use serde_json::json;
use support::{all_below, endpoint, fixture};

const OPTS: TraceOptions = TraceOptions { registers: false };

/// The fixture's transaction under another name.
fn named(signature: &str) -> ReplayBundle {
    let mut bundle = fixture();
    bundle.transactions[0].signature = signature.to_string();
    bundle
}

fn stream_of(signature: &str) -> String {
    let bundle = named(signature);
    let mut tx = serde_json::to_value(&bundle.transactions[0]).unwrap();
    tx["op"] = json!("tx");
    format!(
        "{}\n{}\n{tx}\n",
        json!({"op": "init", "sysvars": bundle.sysvars, "features": bundle.features}),
        json!({"op": "accounts", "accounts": bundle.accounts}),
    )
}

/// The recorder with `args` and `-o out`: an error is what it says. A replay
/// that ran and does not match the chain's record is none (exit code 2).
fn cli(args: &[&str], input: &str, disabled: bool, out: &Path) -> Result<(), String> {
    let mut command = Command::new(env!("CARGO_BIN_EXE_codetracer-solana-recorder"));
    command.args(args).arg("-o").arg(out);
    command.env_remove("CODETRACER_SOLANA_RECORDER_DISABLED");
    if disabled {
        command.env("CODETRACER_SOLANA_RECORDER_DISABLED", "1");
    }
    let file = tempfile::NamedTempFile::new().unwrap();
    std::fs::write(file.path(), input).unwrap();
    let output = command
        .stdin(Stdio::from(std::fs::File::open(file.path()).unwrap()))
        .output()
        .unwrap();
    match output.status.code() {
        Some(0 | 2) => Ok(()),
        _ => Err(String::from_utf8_lossy(&output.stderr).into_owned()),
    }
}

fn bundle_file(signature: &str) -> tempfile::NamedTempFile {
    let file = tempfile::NamedTempFile::new().unwrap();
    let text = serde_json::to_string(&named(signature)).unwrap();
    std::fs::write(file.path(), text).unwrap();
    file
}

fn text<T>(result: eyre::Result<T>) -> Result<(), String> {
    result.map(|_| ()).map_err(|e| format!("{e:#}"))
}

/// Replays the transaction under `signature` into `out`.
type Way = fn(&str, &Path) -> Result<(), String>;

/// Each way, whether it records, and whether it checks before anything is
/// written at all.
const WAYS: [(&str, Way, bool, bool); 9] = [
    (
        "replay --signature",
        |signature, out| {
            let url = endpoint();
            let signature = format!("--signature={signature}");
            cli(&["replay", &signature, "--rpc-url", &url], "", false, out)
        },
        true,
        true,
    ),
    (
        "replay-bundle",
        |signature, out| {
            let file = bundle_file(signature);
            let path = file.path().to_str().unwrap();
            cli(&["replay-bundle", "--bundle", path], "", false, out)
        },
        true,
        true,
    ),
    (
        "replay-stream",
        |signature, out| cli(&["replay-stream"], &stream_of(signature), false, out),
        true,
        true,
    ),
    (
        "replay-stream without recording",
        |signature, out| cli(&["replay-stream"], &stream_of(signature), true, out),
        false,
        true,
    ),
    (
        "replay_bundle_file",
        |signature, out| {
            text(replay_bundle_file(
                bundle_file(signature).path(),
                out,
                &OPTS,
            ))
        },
        true,
        true,
    ),
    (
        "replay_stream",
        |signature, out| {
            let input = stream_of(signature);
            text(replay_stream(input.as_bytes(), Vec::new(), out, &OPTS))
        },
        true,
        true,
    ),
    (
        "replay_stream_without_recording",
        |signature, out| {
            let input = stream_of(signature);
            text(replay_stream_without_recording(
                input.as_bytes(),
                Vec::new(),
                out,
                &OPTS,
            ))
        },
        false,
        true,
    ),
    // These get the transaction itself. No reader has checked it.
    (
        "replay_bundle",
        |signature, out| text(replay_bundle(&named(signature), out, &OPTS)),
        true,
        false,
    ),
    (
        "run_transaction",
        |signature, out| {
            let bundle = named(signature);
            let mut replay = Replay::new(&bundle).unwrap();
            let tx = &bundle.transactions[0];
            let mut summary = Summary::default();
            text(run_transaction(&mut replay, tx, out, &OPTS, &mut summary))
        },
        true,
        true,
    ),
];

fn refuses_what_is_no_signature(name: &str) {
    for (way, replay, _, before_anything) in WAYS.into_iter().filter(|way| way.0 == name) {
        let root = tempfile::tempdir().unwrap();
        // Deep enough for every path here to stay in this folder.
        let out = root.path().join("a/b/out");
        std::fs::create_dir_all(&out).unwrap();
        let absolute = root.path().join("absolute").display().to_string();
        let before = all_below(root.path());
        for bad in ["..", "../..", "../../beside", absolute.as_str(), ""] {
            let e = replay(bad, &out).expect_err(&format!("{way}: {bad:?} is no signature"));
            assert!(e.contains("invalid transaction signature"), "{way}: {e}");
            let mut after = all_below(root.path());
            if !before_anything {
                // Begun before the first transaction.
                after.retain(|p| *p != out.join("verdicts.jsonl"));
            }
            assert_eq!(after, before, "{way}: {bad:?}");
        }
    }
}

#[test]
fn a_trace_folder_is_only_made_for_a_signature() {
    for (way, ..) in WAYS {
        if !["replay_bundle", "run_transaction"].contains(&way) {
            refuses_what_is_no_signature(way);
        }
    }
}

#[test]
fn replay_bundle_only_makes_a_folder_for_a_signature() {
    refuses_what_is_no_signature("replay_bundle");
}

#[test]
fn run_transaction_only_makes_a_folder_for_a_signature() {
    refuses_what_is_no_signature("run_transaction");
}

#[test]
fn a_trace_is_in_the_folder_of_its_signature() {
    let good = fixture().transactions[0].signature.clone();
    for (way, replay, records, _) in WAYS {
        let out = tempfile::tempdir().unwrap();
        replay(&good, out.path()).unwrap_or_else(|e| panic!("{way}: {e}"));
        let folder = out.path().join("traces").join(&good);
        let container = folder.join(format!("{good}.ct"));
        assert_eq!(container.is_file(), records, "{way}");
        assert_eq!(all_below(out.path()).is_empty(), !records, "{way}");
    }
}

/// This one is given the folder. The signature only names a file in it.
#[test]
fn a_trace_written_into_a_given_folder_stays_there() {
    let good = fixture().transactions[0].signature.clone();
    let root = tempfile::tempdir().unwrap();
    let absolute = root.path().join("absolute").display().to_string();
    for signature in [
        "..",
        "../..",
        "../../beside",
        absolute.as_str(),
        "",
        good.as_str(),
    ] {
        let bundle = named(signature);
        let mut replay = Replay::new(&bundle).unwrap();
        let TxOutcome::Executed(exec) = replay.execute(&bundle.transactions[0]).unwrap() else {
            panic!("the transaction runs");
        };
        let listings = exec
            .instructions
            .iter()
            .filter_map(|r| r.listing)
            .filter_map(|key| replay.listing(key).map(|listing| (key, listing)))
            .collect();
        let given = root.path().join("a/b/given");
        std::fs::create_dir_all(given.parent().unwrap()).unwrap();
        // Refused or not, nothing is written anywhere else.
        let written = write_transaction_trace(&exec, &listings, &given, &OPTS);
        assert!(signature != good || written.is_ok());
        for path in all_below(root.path()) {
            assert!(
                path.starts_with(&given) || given.starts_with(&path),
                "{signature:?}: {}",
                path.display()
            );
        }
        std::fs::remove_dir_all(&given).unwrap();
    }
}
