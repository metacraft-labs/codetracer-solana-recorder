//! Every file the recorder writes is a new one: a file that is already there is
//! replaced, a link in its place is refused.

// The links are made as on Unix.
#![cfg(unix)]

mod support;

use std::path::{Path, PathBuf};
use std::process::Command;

use codetracer_solana_recorder::cpi::CpiDetector;
use codetracer_solana_recorder::multi_program::ProgramRegistry;
use codetracer_solana_recorder::onchain::ctfs::TraceOptions;
use codetracer_solana_recorder::onchain::replay_bundle;
use codetracer_solana_recorder::recorder::{record_from_snapshots, record_with_cpi};
use codetracer_solana_recorder::register_trace::RegisterSnapshot;
use codetracer_solana_recorder::tracer_trait::{
    CodeTracerTracer, RegisterTraceTracer, SbpfTracer, replay_snapshots,
};
use support::{all_below, endpoint, fixture};

fn text<T>(result: eyre::Result<T>) -> Result<(), String> {
    result.map(|_| ()).map_err(|e| format!("{e:#}"))
}

type Record<'a> = &'a dyn Fn(&Path) -> Result<(), String>;

/// The files `record` writes into a new folder. `files` are the ends of the
/// names there have to be.
fn written_by(record: Record, files: &[&str]) -> Vec<PathBuf> {
    let out = tempfile::tempdir().unwrap();
    record(out.path()).unwrap();
    let written: Vec<PathBuf> = all_below(out.path())
        .into_iter()
        .filter(|p| p.is_file())
        .map(|p| p.strip_prefix(out.path()).unwrap().to_path_buf())
        .collect();
    for end in files {
        assert!(
            written.iter().any(|p| p.to_string_lossy().ends_with(end)),
            "no {end} in {written:?}"
        );
    }
    written
}

/// Records twice into one folder. The files are new ones, so what another name
/// of an old one shows does not change.
fn replaces_files(record: Record, files: &[&str]) {
    let written = written_by(record, files);
    let out = tempfile::tempdir().unwrap();
    let other = tempfile::tempdir().unwrap();
    record(out.path()).unwrap();
    for (n, file) in written.iter().enumerate() {
        std::fs::write(out.path().join(file), "old").unwrap();
        std::fs::hard_link(out.path().join(file), other.path().join(n.to_string())).unwrap();
    }
    record(out.path()).unwrap();
    for (n, file) in written.iter().enumerate() {
        let old = std::fs::read(other.path().join(n.to_string())).unwrap();
        assert!(old == b"old", "{file:?} was written into the old file");
        assert_ne!(std::fs::read(out.path().join(file)).unwrap(), b"old");
    }
    let again: Vec<_> = all_below(out.path())
        .into_iter()
        .filter(|p| p.is_file())
        .collect();
    assert_eq!(again.len(), written.len(), "{again:?}");
}

/// Records into one new folder after another, each with a link in place of one
/// of the files: to a file, and to nothing.
fn refuses_links(record: Record, files: &[&str]) {
    for file in written_by(record, files) {
        for there in [true, false] {
            let out = tempfile::tempdir().unwrap();
            let elsewhere = tempfile::tempdir().unwrap();
            let target = elsewhere.path().join("target");
            if there {
                std::fs::write(&target, "kept").unwrap();
            }
            let link = out.path().join(&file);
            std::fs::create_dir_all(link.parent().unwrap()).unwrap();
            std::os::unix::fs::symlink(&target, &link).unwrap();

            let result = record(out.path());
            let kept = std::fs::read(&target).ok();
            assert!(
                kept.as_deref() == there.then_some(b"kept".as_slice()),
                "{file:?} was written through the link"
            );
            let e = result.expect_err(&format!("{file:?} is a link"));
            assert!(e.contains("refusing to write"), "{file:?}: {e}");
            let name = file.file_name().unwrap().to_string_lossy();
            assert!(e.contains(&*name), "{file:?}: {e}");
            assert!(link.is_symlink(), "{file:?}");
        }
    }
}

fn replay(check: fn(Record, &[&str])) {
    check(
        &|out| {
            let opts = TraceOptions { registers: false };
            text(replay_bundle(&fixture(), out, &opts))
        },
        &[
            "verdicts.jsonl",
            "held-state.json",
            "replay.bundle.json",
            "transaction.txt",
            ".sbf",
            ".ct",
        ],
    );
}

#[test]
fn the_files_of_a_replay_are_new_ones() {
    replay(replaces_files);
}

#[test]
fn the_files_of_a_replay_are_not_written_through_a_link() {
    replay(refuses_links);
}

fn fetch(check: fn(Record, &[&str])) {
    let url = endpoint();
    let signature = fixture().transactions[0].signature.clone();
    check(
        &|out| {
            let output = Command::new(env!("CARGO_BIN_EXE_codetracer-solana-recorder"))
                .args(["replay", "--signature", &signature, "--rpc-url", &url, "-o"])
                .arg(out)
                .env_remove("CODETRACER_SOLANA_RECORDER_DISABLED")
                .output()
                .unwrap();
            // 2: it ran and does not match the chain's record.
            match output.status.code() {
                Some(0 | 2) => Ok(()),
                _ => Err(String::from_utf8_lossy(&output.stderr).into_owned()),
            }
        },
        &["bundle.json", ".ct"],
    );
}

#[test]
fn the_bundle_of_a_fetched_transaction_is_a_new_file() {
    fetch(replaces_files);
}

#[test]
fn the_bundle_of_a_fetched_transaction_is_not_written_through_a_link() {
    fetch(refuses_links);
}

fn snapshots() -> Vec<RegisterSnapshot> {
    (0..3)
        .map(|pc| {
            let mut registers = [0; 12];
            registers[11] = pc;
            RegisterSnapshot { registers }
        })
        .collect()
}

fn record_snapshots(check: fn(Record, &[&str])) {
    let lines = [(0, "a.rs", 1), (1, "a.rs", 2), (2, "a.rs", 3)];
    check(
        &|out| {
            text(record_from_snapshots(
                &snapshots(),
                &lines,
                Path::new("a.rs"),
                out,
            ))
        },
        &["a.ct"],
    );
}

#[test]
fn a_recording_of_snapshots_is_a_new_file() {
    record_snapshots(replaces_files);
}

#[test]
fn a_recording_of_snapshots_is_not_written_through_a_link() {
    record_snapshots(refuses_links);
}

fn record_calls(check: fn(Record, &[&str])) {
    check(
        &|out| {
            let mut registry = ProgramRegistry::new();
            let lines = (0..3).map(|pc| (pc, "a.rs".to_string(), 1)).collect();
            registry.add_synthetic_program("a", 0..100, lines);
            let mut detector = CpiDetector::new(0..100);
            text(record_with_cpi(
                &snapshots(),
                &registry,
                &mut detector,
                Path::new("a.rs"),
                out,
            ))
        },
        &["a.ct"],
    );
}

#[test]
fn a_recording_with_calls_between_programs_is_a_new_file() {
    record_calls(replaces_files);
}

#[test]
fn a_recording_with_calls_between_programs_is_not_written_through_a_link() {
    record_calls(refuses_links);
}

fn trace(check: fn(Record, &[&str])) {
    check(
        &|out| {
            let lines = (0..3).map(|pc| (pc, "a.rs".to_string(), 1)).collect();
            let mut tracer = CodeTracerTracer::new(Path::new("a.rs"), out, lines)
                .map_err(|e| format!("{e:#}"))?;
            replay_snapshots(&mut tracer, &snapshots());
            text(tracer.finish())
        },
        &["a.ct"],
    );
}

#[test]
fn a_recording_of_a_tracer_is_a_new_file() {
    trace(replaces_files);
}

#[test]
fn a_recording_of_a_tracer_is_not_written_through_a_link() {
    trace(refuses_links);
}

fn trace_registers(check: fn(Record, &[&str])) {
    check(
        &|out| {
            let mut tracer =
                RegisterTraceTracer::new(&out.join("a.regs")).map_err(|e| format!("{e:#}"))?;
            tracer.on_step(0, 0, &[0; 12]);
            text(tracer.finish())
        },
        &["a.regs"],
    );
}

#[test]
fn a_register_file_is_a_new_file() {
    trace_registers(replaces_files);
}

#[test]
fn a_register_file_is_not_written_through_a_link() {
    trace_registers(refuses_links);
}

/// The library also writes this one, for a moment.
#[test]
fn a_link_in_place_of_the_compact_container_is_refused() {
    let lines = [(0, "a.rs", 1), (1, "a.rs", 2), (2, "a.rs", 3)];
    let record = |out: &Path| record_from_snapshots(&snapshots(), &lines, Path::new("a.rs"), out);
    let out = tempfile::tempdir().unwrap();
    let elsewhere = tempfile::tempdir().unwrap();
    let target = elsewhere.path().join("target");
    let compact = out.path().join("a.ct.compact.tmp");
    std::fs::write(&target, "kept").unwrap();
    std::os::unix::fs::symlink(&target, &compact).unwrap();
    let container = out.path().join("a.ct");
    std::fs::write(&container, "an earlier recording").unwrap();
    let e = text(record(out.path())).expect_err("a link");
    assert!(e.contains("refusing to write"), "{e}");
    assert!(e.contains("a.ct.compact.tmp"), "{e}");
    assert_eq!(std::fs::read_to_string(&target).unwrap(), "kept");
    assert_eq!(std::fs::read(&container).unwrap(), b"an earlier recording");

    // One that an earlier recording left.
    std::fs::remove_file(&compact).unwrap();
    std::fs::write(&compact, "old").unwrap();
    record(out.path()).unwrap();
    assert_eq!(all_below(out.path()), [container]);
}

/// The names the library gives are the ones that are checked.
#[test]
fn a_container_is_named_after_the_last_part_of_the_program() {
    for (program, container) in [
        ("a.rs", "a.ct"),
        ("some/where/a.b.rs", "a.b.ct"),
        ("/some/where/a", "a.ct"),
        ("a b.", "a b..ct"),
        ("a..b", "a..ct"),
        ("a.b..", "a.ct"),
        ("...", "....ct"),
        (".hidden", ".hidden.ct"),
    ] {
        let out = tempfile::tempdir().unwrap();
        let file = out.path().join(container);
        let record = || record_from_snapshots(&snapshots(), &[], Path::new(program), out.path());
        record().unwrap();
        assert_eq!(all_below(out.path()), [file.as_path()], "{program}");
        std::fs::remove_file(&file).unwrap();
        std::os::unix::fs::symlink(out.path().join("nothing"), &file).unwrap();
        let e = text(record()).expect_err(program);
        assert!(e.contains("refusing to write"), "{program}: {e}");
        assert_eq!(all_below(out.path()), [file.as_path()], "{program}");
    }
    for program in ["", ".", "..", "some/..", "some/", "a\0b.rs"] {
        let out = tempfile::tempdir().unwrap();
        let result = record_from_snapshots(&snapshots(), &[], Path::new(program), out.path());
        let e = text(result).expect_err(program);
        assert!(e.contains("cannot name a recording"), "{program:?}: {e}");
        assert!(all_below(out.path()).is_empty(), "{program:?}");
    }
}

/// The container grows in its place. After an error it has what was recorded
/// until then, not an earlier recording.
#[test]
fn a_recording_that_ends_early_keeps_its_own_container() {
    let out = tempfile::tempdir().unwrap();
    let container = out.path().join("a.ct");
    std::fs::write(&container, "old").unwrap();
    let lines = (0..3).map(|pc| (pc, "a.rs".to_string(), 1)).collect();
    let mut tracer = CodeTracerTracer::new(Path::new("a.rs"), out.path(), lines).unwrap();
    assert!(container.is_file(), "from the start");
    replay_snapshots(&mut tracer, &snapshots());
    // Never finished.
    drop(tracer);
    let bytes = std::fs::read(&container).unwrap();
    assert_eq!(bytes[..5], [0xC0, 0xDE, 0x72, 0xAC, 0xE2]);
}
