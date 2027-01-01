//! A transaction of `replay-stream` has a signature, or the stream ends there
//! with an error, as for every other operation that is none.

mod support;

use std::path::Path;

use codetracer_solana_recorder::onchain::ctfs::TraceOptions;
use codetracer_solana_recorder::onchain::{replay_stream, replay_stream_without_recording};
use serde_json::{Value, json};
use support::{all_below, fixture};

/// Streams `init`, `accounts`, and the fixture's transaction once with each of
/// `signatures`. Returns the answers and what the stream ended with.
fn stream(signatures: &[&str], out: &Path, record: bool) -> (Vec<Value>, Result<(), String>) {
    let bundle = fixture();
    let mut input = vec![
        json!({"op": "init", "sysvars": bundle.sysvars, "features": bundle.features}),
        json!({"op": "accounts", "accounts": bundle.accounts}),
    ];
    for signature in signatures {
        let mut tx = serde_json::to_value(&bundle.transactions[0]).unwrap();
        tx["op"] = json!("tx");
        tx["trace"] = json!(true);
        tx["signature"] = json!(signature);
        input.push(tx);
    }
    let input: String = input.iter().map(|op| format!("{op}\n")).collect();
    let mut answers = Vec::new();
    let opts = TraceOptions { registers: false };
    let ended = if record {
        replay_stream(input.as_bytes(), &mut answers, out, &opts)
    } else {
        replay_stream_without_recording(input.as_bytes(), &mut answers, out, &opts)
    };
    let answers = String::from_utf8(answers).unwrap();
    (
        answers
            .lines()
            .map(|line| serde_json::from_str(line).unwrap())
            .collect(),
        ended.map(|_| ()).map_err(|e| format!("{e:#}")),
    )
}

#[test]
fn a_streamed_transaction_without_a_signature_ends_the_stream() {
    let good = fixture().transactions[0].signature.clone();
    for record in [true, false] {
        let root = tempfile::tempdir().unwrap();
        // Deep enough for every path here to stay in this folder.
        let out = root.path().join("a/b/out");
        std::fs::create_dir_all(&out).unwrap();
        let absolute = root.path().join("absolute").display().to_string();
        let before = all_below(root.path());
        for bad in [
            "..",
            "../..",
            "../../beside",
            absolute.as_str(),
            "",
            // The length of an address.
            "11111111111111111111111111111111",
        ] {
            let (answers, ended) = stream(&[bad, &good], &out, record);
            let e = ended.expect_err(&format!("{bad:?} is no signature (recording: {record})"));
            assert!(e.contains("input line 3"), "{e}");
            assert!(e.contains("does not carry a usable signature"), "{e}");
            // The operations before it were answered; the one after it was not
            // run on a state nobody knows.
            assert_eq!(answers.len(), 2, "{answers:?}");
            assert_eq!(all_below(root.path()), before, "{bad:?}");
        }
    }
}

#[test]
fn a_streamed_transaction_with_a_signature_is_replayed() {
    let good = fixture().transactions[0].signature.clone();
    for record in [true, false] {
        let out = tempfile::tempdir().unwrap();
        let (answers, ended) = stream(&[&good], out.path(), record);
        ended.unwrap();
        assert_eq!(answers.len(), 3);
        assert_eq!(answers[2]["executed"], json!(true), "{}", answers[2]);
        let container = out
            .path()
            .join("traces")
            .join(&good)
            .join(format!("{good}.ct"));
        assert_eq!(container.is_file(), record);
        assert_eq!(all_below(out.path()).is_empty(), !record);
    }
}

/// One before it was recorded: it stays as it is.
#[test]
fn the_transactions_before_one_without_a_signature_stay_recorded() {
    let good = fixture().transactions[0].signature.clone();
    let out = tempfile::tempdir().unwrap();
    let (_, ended) = stream(&[&good], out.path(), true);
    ended.unwrap();
    let recorded = all_below(out.path());

    let out = tempfile::tempdir().unwrap();
    let (answers, ended) = stream(&[&good, ".."], out.path(), true);
    assert!(ended.unwrap_err().contains("input line 4"));
    assert_eq!(answers.len(), 3);
    assert_eq!(all_below(out.path()).len(), recorded.len());
}
