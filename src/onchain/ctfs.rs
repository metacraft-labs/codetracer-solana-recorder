//! Writes one replayed transaction as a CodeTracer trace.
//!
//! Positions are T1: a step points at the executed instruction's line in a
//! disassembly listing of the program's own executable, never at a source
//! line guessed from text. Two files carry the positions:
//!
//! * `transaction.txt` — the transaction's whole instruction trace, one line
//!   per invocation, indented by stack height. A builtin program (which runs
//!   no SBF) and the transaction frame itself step here.
//! * `listings/<program>-<text key>.sbf` — one per executable that ran.
//!
//! Frames are exact rather than inferred. An internal call is a `call`/`callx`
//! after which the VM's next instruction is not the following one; its frame
//! ends when the VM reaches the return address that call pushed. A
//! cross-program invocation is the `sol_invoke_signed_*` syscall, and its
//! frame is the next invocation the runtime records as made by this one — the same
//! entry the runtime recorded, so the callee's steps are attributed to the
//! callee. Values are the VM's registers, named `r0`..`r10`: machine state,
//! labelled as what it is, never presented as recovered variables.

use std::collections::HashMap;
use std::io::Write as _;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use codetracer_trace_types::{EventLogKind, Line, NONE_VALUE, TypeKind, ValueRecord};
use codetracer_trace_writer_nim::trace_writer::TraceWriter;
use codetracer_trace_writer_nim::{NimTraceWriter, TraceEventsFileFormat};
use eyre::{Result, bail, eyre};

use super::engine::{InstructionRecord, TxExecution};
use super::listing::{Flow, Listing};

pub struct TraceOptions {
    /// Record `r0`..`r10` at every step.
    pub registers: bool,
}

pub struct WrittenTrace {
    pub dir: PathBuf,
    pub steps: u64,
    pub calls: u64,
    pub listings: Vec<PathBuf>,
}

struct Ctx<'a> {
    writer: &'a mut dyn TraceWriter,
    u64_type: codetracer_trace_types::TypeId,
    tx_path: PathBuf,
    listing_paths: HashMap<u64, PathBuf>,
    listings: HashMap<u64, Arc<Listing>>,
    records: &'a [InstructionRecord],
    /// `transaction.txt` line of each instruction-trace entry.
    record_line: Vec<u32>,
    opts: &'a TraceOptions,
    steps: u64,
    calls: u64,
}

/// Create `path`, refusing an entry that is already there and is not a real
/// directory.
///
/// `create_dir_all` treats ANY existing entry as success and follows a symbolic
/// link, so a link planted where the recorder is about to write sends the write
/// wherever the link points. `create_dir` answers `AlreadyExists` instead, and
/// `symlink_metadata` then describes the entry ITSELF rather than what it points
/// at, so a link is never mistaken for the directory it names.
///
/// An existing real directory is reused on purpose. Replaying the same bundle
/// twice into one output folder is a use this code already supports --
/// `verdicts.jsonl` is truncated rather than refused -- and two transactions in
/// one bundle may carry the same signature; neither must turn into an error.
///
/// Apply it only below the output folder the person named. That folder may
/// legitimately be a link of their own, and it is not this code's to judge.
pub fn create_dir_refusing_planted_entry(path: &Path) -> Result<()> {
    match std::fs::create_dir(path) {
        Ok(()) => Ok(()),
        Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => {
            let found = std::fs::symlink_metadata(path)
                .map_err(|e| eyre!("cannot inspect {}: {e}", path.display()))?;
            if found.is_dir() {
                return Ok(());
            }
            let kind = if found.file_type().is_symlink() {
                "a symbolic link"
            } else {
                "a file or another kind of entry"
            };
            bail!(
                "refusing to write into {}: {} is already there. A bundle's `signature` field \
                 names this folder, so an entry planted here would put the trace somewhere else \
                 entirely. Remove it, or replay into a different --out-dir.",
                path.display(),
                kind
            )
        }
        Err(e) => Err(eyre!("cannot create {}: {e}", path.display())),
    }
}

/// Whether a file is already at `path`. Anything else, a link too, is refused.
fn is_old_file(path: &Path) -> Result<bool> {
    match std::fs::symlink_metadata(path) {
        Ok(found) if found.is_file() => Ok(true),
        Ok(_) => bail!(
            "refusing to write {}: something that is not a file is already there. Remove it, or \
             use a different --out-dir.",
            path.display()
        ),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(false),
        Err(e) => bail!("cannot inspect {}: {e}", path.display()),
    }
}

fn remove_old_file(path: &Path) -> Result<()> {
    if is_old_file(path)? {
        std::fs::remove_file(path).map_err(|e| eyre!("cannot replace {}: {e}", path.display()))?;
    }
    Ok(())
}

/// A new, empty file at `path`, open for writing. A file that is already there
/// is replaced; anything else, a link too, is refused. `create_new` holds this
/// for an entry that appears in between as well.
pub fn create_new_file(path: &Path) -> Result<std::fs::File> {
    remove_old_file(path)?;
    std::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(path)
        .map_err(|e| eyre!("cannot write {}: {e}", path.display()))
}

/// Write `text` into a new file at `path`, see [`create_new_file`].
pub fn write_new_file(path: &Path, text: &[u8]) -> Result<()> {
    create_new_file(path)?
        .write_all(text)
        .map_err(|e| eyre!("cannot write {}: {e}", path.display()))
}

/// The name the trace writer gives to a container, without `.ct`: the last part
/// of the program's name up to its extension, by the rule of the writer, which
/// is not the one of `Path`. A dot at the end or before another one starts no
/// extension. `None` for a name that is no file's.
fn container_stem(program: &str) -> Option<&str> {
    let name = program.rsplit(std::path::is_separator).next()?;
    if matches!(name, "" | "." | "..") || program.contains('\0') {
        return None;
    }
    let bytes = name.as_bytes();
    let dot = (1..bytes.len() - 1)
        .rev()
        .find(|&i| bytes[i] == b'.' && bytes[i + 1] != b'.');
    Some(&name[..dot.unwrap_or(name.len())])
}

/// Start the container of `program`'s recording in `out_dir`. The trace writer
/// opens the file itself and names it after the program: `<stem>.ct`, and
/// `<stem>.ct.compact.tmp` for a moment when it is closed. Both are made way for
/// here, as in [`create_new_file`]. It grows in its place, and what was recorded
/// before an error can be read there.
pub fn begin_container(writer: &mut dyn TraceWriter, program: &str, out_dir: &Path) -> Result<()> {
    let stem = container_stem(program)
        .ok_or_else(|| eyre!("cannot name a recording after {program:?}"))?;
    let container = out_dir.join(format!("{stem}.ct"));
    let compact = out_dir.join(format!("{stem}.ct.compact.tmp"));
    // Both are looked at first: a refusal leaves an earlier recording as it is.
    for path in [&container, &compact] {
        is_old_file(path)?;
    }
    for path in [&container, &compact] {
        remove_old_file(path)?;
    }
    writer
        .begin_writing_trace_events(&out_dir.join("trace.bin"))
        .map_err(|e| eyre!("{e}"))?;
    // Without the native recorder around this one, the file is there now.
    is_old_file(&container)?;
    Ok(())
}

pub fn write_transaction_trace(
    exec: &TxExecution,
    listings: &HashMap<u64, Arc<Listing>>,
    out_dir: &Path,
    opts: &TraceOptions,
) -> Result<WrittenTrace> {
    // Both of these sit below the person's output folder and are made here, so
    // an existing entry that is not a real directory is refused instead of
    // being written through. The per-transaction folder is named by a bundle's
    // `signature` field, which arrives from outside the recorder.
    create_dir_refusing_planted_entry(out_dir)?;
    create_dir_refusing_planted_entry(&out_dir.join("listings"))?;
    let out_dir = std::fs::canonicalize(out_dir)?;

    // transaction.txt: header, then one line per instruction-trace entry.
    let mut tx_lines = vec![
        format!("transaction {}", exec.signature),
        format!("slot {}", exec.slot),
    ];
    // Listed as a tree: each invocation followed by the ones it made.
    let mut record_line = vec![0u32; exec.instructions.len()];
    let mut order: Vec<usize> = exec
        .instructions
        .iter()
        .enumerate()
        .filter(|(_, r)| r.caller.is_none())
        .map(|(i, _)| i)
        .rev()
        .collect();
    while let Some(i) = order.pop() {
        let r = &exec.instructions[i];
        let indent = "  ".repeat(r.stack_height.saturating_sub(1));
        let kind = if r.registers.is_some() {
            "sbf"
        } else {
            "builtin"
        };
        tx_lines.push(format!(
            "{indent}[{}] {} ({kind})",
            r.index_in_trace, r.program_id
        ));
        record_line[i] = tx_lines.len() as u32;
        order.extend(
            children_of(&exec.instructions, r.index_in_trace)
                .into_iter()
                .rev(),
        );
    }
    // Paths are recorded RELATIVE to the trace directory: an absolute path
    // would put the directory a trace happened to be written in into the
    // container's bytes, and the same execution rebuilt elsewhere would differ.
    let tx_path = PathBuf::from("transaction.txt");
    write_new_file(
        &out_dir.join(&tx_path),
        (tx_lines.join("\n") + "\n").as_bytes(),
    )?;

    let mut listing_paths = HashMap::new();
    let mut used = HashMap::new();
    for r in &exec.instructions {
        if let Some(key) = r.listing {
            if let std::collections::hash_map::Entry::Vacant(slot) = listing_paths.entry(key) {
                let listing = listings
                    .get(&key)
                    .ok_or_else(|| eyre!("no listing for executable {key:016x}"))?;
                let path =
                    PathBuf::from("listings").join(format!("{}-{key:016x}.sbf", r.program_id));
                write_new_file(&out_dir.join(&path), listing.text().as_bytes())?;
                slot.insert(path);
                used.insert(key, listing.clone());
            }
        }
    }

    // The recording's identity is DERIVED, not minted, so the same execution
    // always writes the same container bytes; a trace rebuilt from its bundle
    // in a sandbox is then byte-identical to the one the capture wrote.
    let mut writer = Box::new(NimTraceWriter::new(
        &exec.signature,
        &[],
        TraceEventsFileFormat::Ctfs,
    ));
    writer
        .set_recording_id(&recording_id(exec.block_time, &exec.signature))
        .map_err(|e| eyre!("{e}"))?;
    begin_container(&mut *writer, &exec.signature, &out_dir)?;
    TraceWriter::start(&mut *writer, &tx_path, Line(1));
    let u64_type = TraceWriter::ensure_type_id(&mut *writer, TypeKind::Int, "u64");

    let mut ctx = Ctx {
        writer: &mut *writer,
        u64_type,
        tx_path: tx_path.clone(),
        listing_paths: listing_paths.clone(),
        listings: used,
        records: &exec.instructions,
        record_line,
        opts,
        steps: 0,
        calls: 0,
    };

    let root = TraceWriter::ensure_function_id(
        ctx.writer,
        &format!("transaction {}", exec.signature),
        &tx_path,
        Line(1),
    );
    TraceWriter::register_call(ctx.writer, root, vec![]);
    TraceWriter::register_step(ctx.writer, &tx_path, Line(1));
    ctx.steps += 1;

    for i in 0..exec.instructions.len() {
        if exec.instructions[i].caller.is_none() {
            ctx.invocation(i)?;
        }
    }

    TraceWriter::register_return(ctx.writer, NONE_VALUE);
    let (steps, calls) = (ctx.steps, ctx.calls);
    TraceWriter::finish_writing_trace_events(&mut *writer).map_err(|e| eyre!("{e}"))?;
    writer
        .write_meta_dat("codetracer-solana-recorder")
        .map_err(|e| eyre!("{e}"))?;
    writer.close().map_err(|e| eyre!("{e}"))?;

    Ok(WrittenTrace {
        dir: out_dir.clone(),
        steps,
        calls,
        listings: listing_paths
            .into_values()
            .map(|p| out_dir.join(p))
            .collect(),
    })
}

/// A UUIDv7 for the recording, derived from the transaction: the block time
/// as its millisecond timestamp, and SHA-256 of the signature for the 74 bits
/// a minted UUIDv7 would fill at random.
pub fn recording_id(block_time: Option<i64>, signature: &str) -> String {
    use sha2::{Digest, Sha256};
    let ms = (block_time.unwrap_or(0).max(0) as u64).saturating_mul(1000) & 0xffff_ffff_ffff;
    let h = Sha256::digest(signature.as_bytes());
    let mut b = [0u8; 16];
    b[..6].copy_from_slice(&ms.to_be_bytes()[2..]);
    b[6..].copy_from_slice(&h[..10]);
    b[6] = 0x70 | (b[6] & 0x0f);
    b[8] = 0x80 | (b[8] & 0x3f);
    let x: String = b.iter().map(|v| format!("{v:02x}")).collect();
    format!(
        "{}-{}-{}-{}-{}",
        &x[0..8],
        &x[8..12],
        &x[12..16],
        &x[16..20],
        &x[20..32]
    )
}

/// Positions (in `records`) of the invocations `caller` made, in order.
fn children_of(records: &[InstructionRecord], caller: usize) -> Vec<usize> {
    records
        .iter()
        .enumerate()
        .filter(|(_, r)| r.caller == Some(caller))
        .map(|(i, _)| i)
        .collect()
}

impl Ctx<'_> {
    /// Writes the invocation at `index` (a frame, its steps, and every
    /// invocation it made).
    fn invocation(&mut self, index: usize) -> Result<()> {
        let records = self.records;
        let record = &records[index];
        let height = record.stack_height;
        // Direct children, in the order the runtime invoked them.
        let mut children: std::collections::VecDeque<usize> =
            children_of(records, record.index_in_trace).into();

        let line = self.record_line[index];
        let label = if height == 1 {
            format!(
                "instruction {} → {}",
                record.index_in_trace, record.program_id
            )
        } else {
            format!("cpi → {}", record.program_id)
        };
        let fid =
            TraceWriter::ensure_function_id(self.writer, &label, &self.tx_path, Line(line as i64));
        TraceWriter::register_call(self.writer, fid, vec![]);
        self.calls += 1;

        match (&record.registers, record.listing) {
            (Some(regs), Some(key)) => {
                let listing = self
                    .listings
                    .get(&key)
                    .cloned()
                    .ok_or_else(|| eyre!("no listing for {key:016x}"))?;
                let path = self.listing_paths[&key].clone();
                self.steps_of(regs, &listing, &path, &mut children)?;
            }
            _ => {
                TraceWriter::register_step(self.writer, &self.tx_path, Line(line as i64));
                self.steps += 1;
                // A builtin can itself invoke programs (rarely); keep their
                // frames rather than dropping them.
                while let Some(c) = children.pop_front() {
                    self.invocation(c)?;
                }
            }
        }
        // Children the caller's register trace did not reach (an aborted
        // invocation) are still written, so no executed program goes missing.
        while let Some(c) = children.pop_front() {
            self.invocation(c)?;
        }
        TraceWriter::register_return(self.writer, NONE_VALUE);
        Ok(())
    }

    fn steps_of(
        &mut self,
        regs: &[[u64; 12]],
        listing: &Listing,
        path: &Path,
        children: &mut std::collections::VecDeque<usize>,
    ) -> Result<()> {
        // Return addresses of the internal calls currently open.
        let mut returns: Vec<usize> = Vec::new();
        for (j, entry) in regs.iter().enumerate() {
            let pc = entry[11] as usize;
            TraceWriter::register_step(self.writer, path, Line(listing.line_of(pc) as i64));
            self.steps += 1;
            if self.opts.registers {
                for (r, value) in entry.iter().take(11).enumerate() {
                    TraceWriter::register_variable_with_full_value(
                        self.writer,
                        &format!("r{r}"),
                        ValueRecord::Int {
                            i: *value as i64,
                            type_id: self.u64_type,
                        },
                    );
                }
            }
            let next_pc = regs.get(j + 1).map(|e| e[11] as usize);
            match listing.flow_of(pc) {
                Flow::Call { syscall } => {
                    if next_pc.is_some_and(|n| n != pc + 1) {
                        let target = next_pc.unwrap();
                        let fid = TraceWriter::ensure_function_id(
                            self.writer,
                            &listing.function_name(target),
                            path,
                            Line(listing.line_of(target) as i64),
                        );
                        TraceWriter::register_call(self.writer, fid, vec![]);
                        self.calls += 1;
                        returns.push(pc + 1);
                    } else {
                        let name = syscall.clone().unwrap_or_else(|| "syscall".into());
                        TraceWriter::register_special_event(
                            self.writer,
                            EventLogKind::TraceLogEvent,
                            "syscall",
                            &name,
                        );
                        if name.starts_with("sol_invoke_signed") {
                            if let Some(c) = children.pop_front() {
                                self.invocation(c)?;
                            }
                        }
                    }
                }
                Flow::Exit => {
                    if let (Some(&ret), Some(n)) = (returns.last(), next_pc) {
                        if n == ret {
                            returns.pop();
                            TraceWriter::register_return(
                                self.writer,
                                ValueRecord::Int {
                                    i: entry[0] as i64,
                                    type_id: self.u64_type,
                                },
                            );
                        }
                    }
                }
                Flow::Plain => {}
            }
        }
        // An invocation that aborted inside an internal call leaves its
        // frames open; close them so the instruction frame closes cleanly.
        for _ in returns {
            TraceWriter::register_return(self.writer, NONE_VALUE);
        }
        Ok(())
    }
}
