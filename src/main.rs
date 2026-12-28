//! CLI entry point for the CodeTracer Solana recorder.
//!
//! Supports the `record` subcommand which takes a compiled Solana program
//! ELF file (.so), runs it through the SBF VM with register tracing enabled,
//! and writes the CodeTracer trace output files.
//!
//! Also supports `replay`, which replays a confirmed on-chain transaction
//! through the real runtime against current account state, and
//! `replay-bundle`, which replays a captured bundle offline. Both check every
//! replay against the chain's recorded metadata.
//!
//! The recorder always writes traces in the canonical CodeTracer multi-stream
//! CTFS format (see `Recorder-CLI-Conventions.md` §4 in `codetracer-specs`).
//! No `--format` flag is exposed: human-readable conversion is handled
//! out-of-band by `ct print` (shipped with `codetracer-trace-format-nim`).
//!
//! # Usage
//!
//! ```text
//! # Full pipeline (register trace + DWARF):
//! codetracer-solana-recorder record --regs trace.regs --elf program.so \
//!     -o <output-dir>
//!
//! # Legacy placeholder mode (positional ELF only):
//! codetracer-solana-recorder record <ELF_FILE> \
//!     -o <output-dir>
//!
//! # Replay a confirmed on-chain transaction:
//! codetracer-solana-recorder replay --signature <SIG> \
//!     [--rpc-url <URL>] [-o <out-dir>]
//!
//! # Replay a captured bundle, offline:
//! codetracer-solana-recorder replay-bundle --bundle <bundle.json> [-o <out-dir>]
//! ```
//!
//! # Environment variables
//!
//! * `CODETRACER_SOLANA_RECORDER_OUT_DIR` — fallback for `--out-dir` when the
//!   flag is not given. The CLI flag always wins.
//! * `CODETRACER_SOLANA_RECORDER_DISABLED` — set to `1` or `true` to skip
//!   recording entirely. The recorder still validates its inputs (where
//!   applicable) and propagates a clean exit code.

use std::path::{Path, PathBuf};

use clap::{Parser, Subcommand};
use eyre::{Context, Result};

// ---------------------------------------------------------------------------
// Constants
// ---------------------------------------------------------------------------

/// Environment variable used as a fallback for `--out-dir` when the CLI
/// flag is omitted.  Convention: see `Recorder-CLI-Conventions.md` §5.
const ENV_OUT_DIR: &str = "CODETRACER_SOLANA_RECORDER_OUT_DIR";

/// Environment variable that, when set to `1`/`true`, disables tracing
/// entirely — the recorder runs as a transparent pass-through.
const ENV_DISABLED: &str = "CODETRACER_SOLANA_RECORDER_DISABLED";

/// Default output directory used when neither `--out-dir` nor
/// `CODETRACER_SOLANA_RECORDER_OUT_DIR` is set.
const DEFAULT_OUT_DIR: &str = "./ct-traces/";

// ---------------------------------------------------------------------------
// CLI definition
// ---------------------------------------------------------------------------

/// CodeTracer Solana recorder -- record Solana/SBF program execution traces.
///
/// Traces are always written in the canonical CTFS multi-stream format.
/// To convert a recorded `.ct` bundle to JSON / text for inspection, use
/// `ct print` from `codetracer-trace-format-nim`.
#[derive(Debug, Parser)]
#[command(
    name = "codetracer-solana-recorder",
    version,
    about = "Record Solana program execution traces for CodeTracer (CTFS-only). \
             Use `ct print` from codetracer-trace-format-nim for human-readable conversion.",
    long_about = "Record Solana program execution traces for CodeTracer.\n\
                  \n\
                  Output is always written in the canonical CodeTracer CTFS\n\
                  multi-stream format. Use `ct print` (shipped with the\n\
                  codetracer-trace-format-nim sibling) to convert a recorded\n\
                  `.ct` bundle to JSON or other human-readable forms.\n\
                  \n\
                  Environment variables:\n\
                    CODETRACER_SOLANA_RECORDER_OUT_DIR    fallback for --out-dir\n\
                    CODETRACER_SOLANA_RECORDER_DISABLED   set to 1/true to skip recording"
)]
struct Cli {
    #[command(subcommand)]
    command: Commands,
}

#[derive(Debug, Subcommand)]
enum Commands {
    /// Record execution of a compiled Solana program (ELF/SBF).
    ///
    /// Takes the path to a `.so` ELF file produced by `cargo-build-sbf`,
    /// runs it through the SBF VM with register tracing, and writes
    /// CodeTracer trace files to the output directory.
    Record(RecordArgs),

    /// Replay a confirmed on-chain transaction against CURRENT account state.
    ///
    /// Fetches the transaction, the accounts it names (as they are now), the
    /// program code, sysvars and the cluster's feature accounts, executes it
    /// through the real runtime, and checks it against the chain's record.
    /// Solana's RPC cannot read an account at a past slot, so for almost any
    /// transaction this state is a later post-state and the verdict says
    /// `divergent` (cause `prestate`). Exits 2 unless the verdict is `match`.
    Replay(ReplayArgs),

    /// Replay a bundle of on-chain transactions through the real runtime.
    ///
    /// Executes every transaction in the bundle, in order, through LiteSVM
    /// (Agave's program runtime and SBF VM, register tracing on), checks
    /// each against the chain's recorded metadata, and writes
    /// `verdicts.jsonl`, a trace per transaction the bundle marks `trace`,
    /// and `held-state.json`. No network access.
    ReplayBundle(ReplayBundleArgs),

    /// Keep a replay alive and drive it with JSON operations on stdin.
    ///
    /// `init` (sysvars, feature accounts), then any number of `accounts`,
    /// `tx`, `evict` and `held` operations, one per line; one result line per
    /// operation on stdout. A live capture drives this, because the state it
    /// holds cannot be passed around as a file per block. Traces go under
    /// `<out-dir>/traces/`.
    ReplayStream(ReplayStreamArgs),

    /// Print version information.
    Version,
}

#[derive(Debug, clap::Args)]
struct RecordArgs {
    /// Path to the compiled Solana program ELF file (.so).
    /// Optional when `--elf` names the program. Used as the ELF for
    /// DWARF if `--elf` is not provided.
    elf_file: Option<PathBuf>,

    /// Path to the pre-generated register trace file (.regs binary).
    /// When provided together with --elf, uses the full recording pipeline.
    #[arg(long = "regs")]
    regs_file: Option<PathBuf>,

    /// Path to the unstripped ELF file for DWARF source mapping.
    /// Defaults to the positional ELF_FILE if not provided.
    #[arg(long = "elf")]
    elf_override: Option<PathBuf>,

    /// Directory where the trace files will be written.
    ///
    /// The directory will be created if it does not exist.  Falls back to
    /// the `CODETRACER_SOLANA_RECORDER_OUT_DIR` environment variable when
    /// the flag is omitted.
    #[arg(short = 'o', long = "out-dir")]
    out_dir: Option<PathBuf>,

    /// Path to an Anchor IDL JSON file for account data decoding.
    #[arg(long = "idl")]
    idl: Option<PathBuf>,
}

#[derive(Debug, clap::Args)]
struct ReplayArgs {
    /// Transaction signature to replay (base-58).
    #[arg(long = "signature")]
    signature: String,

    /// Solana JSON-RPC endpoint URL.
    #[arg(long = "rpc-url", default_value = "http://localhost:8899")]
    rpc_url: String,

    /// Directory where the trace files will be written.
    ///
    /// Falls back to the `CODETRACER_SOLANA_RECORDER_OUT_DIR` environment
    /// variable when the flag is omitted.
    #[arg(short = 'o', long = "out-dir")]
    out_dir: Option<PathBuf>,
}

#[derive(Debug, clap::Args)]
struct ReplayStreamArgs {
    /// Directory for traces. Falls back to
    /// `CODETRACER_SOLANA_RECORDER_OUT_DIR`.
    #[arg(short = 'o', long = "out-dir")]
    out_dir: Option<PathBuf>,

    /// Do not record the VM registers r0..r10 at each step.
    #[arg(long = "no-registers")]
    no_registers: bool,
}

#[derive(Debug, clap::Args)]
struct ReplayBundleArgs {
    /// Path to a `codetracer-solana/replay-bundle@1` JSON file.
    #[arg(long = "bundle")]
    bundle: PathBuf,

    /// Directory for verdicts, traces and held state. Falls back to
    /// `CODETRACER_SOLANA_RECORDER_OUT_DIR`.
    #[arg(short = 'o', long = "out-dir")]
    out_dir: Option<PathBuf>,

    /// Do not record the VM registers r0..r10 at each step.
    #[arg(long = "no-registers")]
    no_registers: bool,
}

// ---------------------------------------------------------------------------
// Helpers
// ---------------------------------------------------------------------------

/// Resolve the effective output directory:
///   1. `--out-dir` if given on the CLI.
///   2. `CODETRACER_SOLANA_RECORDER_OUT_DIR` env var.
///   3. `DEFAULT_OUT_DIR` ("./ct-traces/").
fn resolve_out_dir(cli_out_dir: Option<PathBuf>) -> PathBuf {
    if let Some(path) = cli_out_dir {
        return path;
    }
    if let Some(value) = std::env::var_os(ENV_OUT_DIR)
        && !value.is_empty()
    {
        return PathBuf::from(value);
    }
    PathBuf::from(DEFAULT_OUT_DIR)
}

/// Whether the recorder is disabled via env var.  When true, the CLI
/// must execute its target operation in pass-through mode without
/// emitting any trace artefacts.
fn recording_disabled() -> bool {
    match std::env::var(ENV_DISABLED) {
        Ok(value) => {
            let v = value.trim();
            v == "1" || v.eq_ignore_ascii_case("true")
        }
        Err(_) => false,
    }
}

/// Resolve an existing path, naming it in the error when it is missing.
fn require_existing(path: &Path, what: &str) -> Result<PathBuf> {
    path.canonicalize()
        .with_context(|| format!("{what} not found: {}", path.display()))
}

/// Read `path` and refuse anything that does not start with the ELF magic.
fn read_elf_file(path: &Path) -> Result<Vec<u8>> {
    let data = std::fs::read(path)
        .with_context(|| format!("failed to read ELF file: {}", path.display()))?;
    if data.len() < 4 || &data[..4] != b"\x7fELF" {
        eyre::bail!(
            "invalid ELF file: {} — file does not start with the ELF magic number (\\x7fELF)",
            path.display()
        );
    }
    Ok(data)
}

/// A Solana transaction signature is 64 bytes of base-58. Checking that
/// locally means DISABLED (and a bad argument) never needs an RPC call
/// just to reject the input.
fn validate_signature(signature: &str) -> Result<()> {
    let bytes = bs58::decode(signature)
        .into_vec()
        .map_err(|e| eyre::eyre!("invalid transaction signature {signature:?}: {e}"))?;
    if bytes.len() != 64 {
        eyre::bail!(
            "invalid transaction signature {signature:?}: decoded length is {} bytes, expected 64",
            bytes.len()
        );
    }
    Ok(())
}

/// Program ELF and DWARF ELF for `record`.
///
/// `--elf` without a positional names the program (the README form
/// `record --regs … --elf …`). With both, the positional is the program
/// and `--elf` is the unstripped DWARF file. Either way a missing
/// `--elf` path is an error, including when `--regs` is absent.
fn resolve_record_elfs(args: &RecordArgs) -> Result<(PathBuf, PathBuf)> {
    match (&args.elf_file, &args.elf_override) {
        (Some(program), Some(dwarf)) => Ok((
            require_existing(program, "ELF file")?,
            require_existing(dwarf, "ELF override")?,
        )),
        (Some(program), None) => {
            let program = require_existing(program, "ELF file")?;
            Ok((program.clone(), program))
        }
        (None, Some(dwarf)) => {
            let dwarf = require_existing(dwarf, "ELF file")?;
            Ok((dwarf.clone(), dwarf))
        }
        (None, None) => {
            eyre::bail!("record requires an ELF file: pass ELF_FILE or --elf")
        }
    }
}

// ---------------------------------------------------------------------------
// Entry point
// ---------------------------------------------------------------------------

fn main() -> Result<()> {
    let cli = Cli::parse();
    match cli.command {
        Commands::Record(args) => record(args),
        Commands::Replay(args) => replay(args),
        Commands::ReplayBundle(args) => replay_bundle(args),
        Commands::ReplayStream(args) => replay_stream(args),
        Commands::Version => {
            println!("codetracer-solana-recorder {}", env!("CARGO_PKG_VERSION"));
            Ok(())
        }
    }
}

// ---------------------------------------------------------------------------
// `record` implementation
// ---------------------------------------------------------------------------

/// Execute the `record` subcommand.
fn record(args: RecordArgs) -> Result<()> {
    let (elf_path, elf_for_dwarf) = resolve_record_elfs(&args)?;
    let elf_data = read_elf_file(&elf_path)?;
    if elf_for_dwarf != elf_path {
        let _ = read_elf_file(&elf_for_dwarf)?;
    }

    eprintln!("ELF file: {}", elf_path.display());

    let regs_path = match &args.regs_file {
        Some(regs_path) => Some(require_existing(regs_path, "regs file")?),
        None => None,
    };

    if recording_disabled() {
        // Pass-through: the Solana recorder runs the SBF VM itself — so
        // disabling recording simply means "don't emit any trace artefacts".
        eprintln!("{ENV_DISABLED} is set; skipping trace recording (no output written).");
        return Ok(());
    }

    let out_dir = resolve_out_dir(args.out_dir);

    // 2. If --regs is provided, use the full pipeline.
    if let Some(regs_path) = regs_path {
        eprintln!("Register trace: {}", regs_path.display());
        eprintln!("ELF for DWARF: {}", elf_for_dwarf.display());

        let regs_data = std::fs::read(&regs_path)
            .with_context(|| format!("failed to read regs file: {}", regs_path.display()))?;
        let dwarf_data = if elf_for_dwarf == elf_path {
            elf_data
        } else {
            read_elf_file(&elf_for_dwarf)?
        };

        codetracer_solana_recorder::recorder::record_from_traces(
            &regs_data,
            &dwarf_data,
            &elf_path,
            &out_dir,
        )?;

        eprintln!("Trace written to {}", out_dir.display());
        return Ok(());
    }

    // 3. Execute the ELF through the SBF VM with register tracing.
    //    This is the primary recording mode for standalone programs.
    eprintln!("Executing ELF with register tracing...");

    let exec = codetracer_solana_recorder::executor::execute_with_memory_trace(
        &elf_data, 1_000_000, // 1M compute units
    )
    .with_context(|| "SBF VM execution failed")?;

    eprintln!(
        "Execution complete: {} register snapshots",
        exec.regs.len() / 96
    );

    // The debug info comes from `--elf` when that named a different file,
    // otherwise from the program itself, or -- for the stripped copy
    // `cargo build-sbf` deploys -- from the unstripped build of the same
    // code next to it.
    let (debug_data, debug_path) = if elf_for_dwarf != elf_path {
        (read_elf_file(&elf_for_dwarf)?, elf_for_dwarf.clone())
    } else {
        match codetracer_solana_recorder::source_debug::unstripped_build_of(&elf_path) {
            Some(unstripped)
                if !codetracer_solana_recorder::source_debug::has_line_table(&elf_data) =>
            {
                eprintln!(
                    "{} carries no debug info (cargo build-sbf strips its deploy copy); \
                 reading it from the unstripped build {}",
                    elf_path.display(),
                    unstripped.display()
                );
                let data = std::fs::read(&unstripped).with_context(|| {
                    format!("failed to read ELF file: {}", unstripped.display())
                })?;
                (data, unstripped)
            }
            _ => (elf_data.clone(), elf_path.clone()),
        }
    };

    // With DWARF describing the executed code, record at the source level:
    // real files and lines, named locals read through their DWARF
    // locations, and function frames.
    match codetracer_solana_recorder::source_debug::SourceDebugInfo::load(&debug_data, &debug_path)
    {
        Ok(debug)
            if codetracer_solana_recorder::source_recorder::describes_execution(&debug, &exec) =>
        {
            codetracer_solana_recorder::source_recorder::record_execution(
                &exec, &debug, &elf_path, &out_dir,
            )?;
        }
        other => {
            if let Err(e) = other {
                eprintln!("No usable debug info ({e}); recording without source-level locals.");
            } else {
                eprintln!(
                    "The ELF's debug info does not describe the executed code; \
                     recording without source-level locals."
                );
            }
            codetracer_solana_recorder::recorder::record_from_traces(
                &exec.regs,
                &debug_data,
                &elf_path,
                &out_dir,
            )?;
        }
    }

    eprintln!("Trace written to {}", out_dir.display());

    // Keep the recording of a failed run — it is what the user debugs —
    // but do not report success. On-chain replay treats a failed
    // transaction as a successful recording when the replay matches the
    // chain, because the failure is the fact being reproduced. Standalone
    // `record` has no such oracle: a VM fault or instruction-limit stop
    // is a failed run.
    if let Some(err) = &exec.vm_error {
        eyre::bail!("SBF VM execution failed: {err}");
    }

    Ok(())
}

// ---------------------------------------------------------------------------
// `replay` implementation
// ---------------------------------------------------------------------------

/// Execute the `replay` subcommand.
fn replay(args: ReplayArgs) -> Result<()> {
    validate_signature(&args.signature)?;
    if recording_disabled() {
        eprintln!("{ENV_DISABLED} is set; skipping replay recording (no output written).");
        return Ok(());
    }

    let out_dir = resolve_out_dir(args.out_dir);

    let bundle = codetracer_solana_recorder::onchain::fetch::bundle_for_signature(
        &args.rpc_url,
        &args.signature,
    )?;
    std::fs::create_dir_all(&out_dir)?;
    std::fs::write(out_dir.join("bundle.json"), serde_json::to_vec(&bundle)?)?;
    let opts = codetracer_solana_recorder::onchain::ctfs::TraceOptions { registers: true };
    let s = codetracer_solana_recorder::onchain::replay_bundle(&bundle, &out_dir, &opts)?;
    eprintln!(
        "replayed against CURRENT account state: {} match, {} divergent, {} unchecked, {} not executed; \
         verdicts in {}",
        s.matched,
        s.divergent,
        s.unchecked,
        s.not_executed,
        out_dir.join("verdicts.jsonl").display()
    );
    if s.matched == 0 {
        std::process::exit(2);
    }
    Ok(())
}

// ---------------------------------------------------------------------------
// `replay-bundle` implementation
// ---------------------------------------------------------------------------

/// Execute the `replay-bundle` subcommand.
///
/// Exits non-zero when any executed transaction is `divergent` or
/// `unchecked`, so a caller that ignores the verdict file still cannot take a
/// wrong or unverified trace for a good one.
fn replay_bundle(args: ReplayBundleArgs) -> Result<()> {
    // Read once: `--bundle /dev/stdin` and a named pipe cannot be opened a
    // second time. DISABLED still validates the bundle from this parse.
    let bundle = codetracer_solana_recorder::onchain::bundle::read_bundle(&args.bundle)?;
    if recording_disabled() {
        eprintln!("{ENV_DISABLED} is set; skipping bundle replay (no output written).");
        return Ok(());
    }
    let out_dir = resolve_out_dir(args.out_dir);
    let opts = codetracer_solana_recorder::onchain::ctfs::TraceOptions {
        registers: !args.no_registers,
    };
    let s = codetracer_solana_recorder::onchain::replay_bundle(&bundle, &out_dir, &opts)?;
    eprintln!(
        "{} executed ({} match, {} divergent, {} unchecked), {} not executed, {} traced; \
         verdicts in {}",
        s.executed,
        s.matched,
        s.divergent,
        s.unchecked,
        s.not_executed,
        s.traced,
        out_dir.join("verdicts.jsonl").display()
    );
    if s.divergent + s.unchecked > 0 {
        std::process::exit(2);
    }
    Ok(())
}

// ---------------------------------------------------------------------------
// `replay-stream` implementation
// ---------------------------------------------------------------------------

/// Execute the `replay-stream` subcommand.
fn replay_stream(args: ReplayStreamArgs) -> Result<()> {
    let out_dir = resolve_out_dir(args.out_dir);
    let opts = codetracer_solana_recorder::onchain::ctfs::TraceOptions {
        registers: !args.no_registers,
    };
    let stdin = std::io::stdin();
    let stdout = std::io::stdout();
    if recording_disabled() {
        // The protocol is one answer per operation. Validate and answer as
        // each line arrives; do not wait for EOF, and do not write traces.
        codetracer_solana_recorder::onchain::replay_stream_without_recording(
            stdin.lock(),
            stdout.lock(),
            &out_dir,
            &opts,
        )?;
        eprintln!("{ENV_DISABLED} is set; skipping stream replay (no output written).");
        return Ok(());
    }
    let s = codetracer_solana_recorder::onchain::replay_stream(
        stdin.lock(),
        stdout.lock(),
        &out_dir,
        &opts,
    )?;
    eprintln!(
        "{} executed ({} match, {} divergent, {} unchecked), {} not executed, {} traced",
        s.executed, s.matched, s.divergent, s.unchecked, s.not_executed, s.traced
    );
    Ok(())
}
