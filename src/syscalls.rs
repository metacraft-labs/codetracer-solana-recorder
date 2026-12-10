//! Solana on-chain syscall handlers for the standalone recorder VM.
//!
//! The on-chain Solana runtime (agave/programs/bpf_loader/src/syscalls/)
//! exposes a fixed set of syscalls -- ``sol_log_``, ``sol_panic_``,
//! ``sol_memcpy_`` and friends -- that any compiled SBF program may
//! invoke via ``CALL_IMM <hash>``.  The recorder runs the program in a
//! standalone ``solana_sbpf::vm::EbpfVm`` outside the on-chain runtime,
//! so those handlers don't exist by default: any ``CALL_IMM`` to an
//! unregistered hash aborts the VM with ``EbpfError::UnsupportedInstruction``.
//!
//! That manifested concretely against the cross-repo WDIO smoke test
//! (run 27546133542): the entrypoint!()-emitted ``entrypoint`` function
//! deserialises the input region, then calls ``msg!("result: {}", ..)``
//! which lowers to ``sol_log_(ptr, len)``.  Without the handler, the
//! interpreter halted before ``process_instruction``'s ``let sum_val =
//! a + b;`` line ever executed -- so the recorder's PC->source map
//! never connected to lines 25..32 of ``solana_flow_test.rs`` and the
//! DAP server returned only the raw ``r0..r10`` registers when the
//! smoke test queried locals at the (effectively unreached) source
//! position.
//!
//! This module registers the minimum syscall set a typical Solana
//! program touches during entrypoint deserialisation and ``msg!``
//! logging.  Each handler routes the call through the recorder's
//! ``ContextObject`` (so the syscall name appears in the recorder
//! tracer when wired up) and performs the on-chain-equivalent side
//! effect:
//!   * Logging syscalls read the program's memory via the VM's
//!     ``MemoryMapping`` and capture the payload for later display.
//!   * ``sol_panic_`` halts execution with a typed error so the
//!     trace stops cleanly instead of running off the rails.
//!   * Memory syscalls (``sol_memcpy_`` etc.) perform the requested
//!     operation through the same ``MemoryMapping`` so subsequent
//!     program logic sees the expected effect.
//!   * ``sol_alloc_free_`` is provided for completeness with a
//!     bump-allocator semantic identical to the on-chain
//!     ``InvokeContext::allocator`` -- though most modern Solana
//!     programs use the program-side ``BumpAllocator`` (custom_heap_
//!     default!()) and never call this syscall.
//!
//! All handlers also push a record onto the context's syscall log so
//! tests can assert which syscalls a program ended up invoking; the
//! log doubles as the diagnostic surface we'd otherwise need a
//! recorder-internal counter for.

use std::cell::RefCell;
use std::sync::OnceLock;

use solana_program_runtime::execution_budget::{
    SVMTransactionExecutionBudget, SVMTransactionExecutionCost,
};

use solana_sbpf::{
    declare_builtin_function,
    elf::ElfError,
    error::EbpfError,
    memory_region::{AccessType, MemoryMapping},
    program::{BuiltinFunctionDefinition, BuiltinProgram},
    vm::ContextObject,
};

/// Per-VM state for syscall execution.
///
/// Stored inside the recorder's ``ContextObject`` so each syscall can:
///   * Read & write the program's virtual memory through
///     ``memory_mapping`` (the on-chain runtime keeps this in the
///     ``InvokeContext``; we mirror the layout so the syscall
///     implementations are line-for-line translations).
///   * Append a ``SyscallLogEntry`` to ``log`` -- the recorder's
///     unit tests and the diagnostic ``Execution result:`` printout
///     consume this to figure out *which* syscalls a program touched.
///   * Track the bump-allocator position for the legacy
///     ``sol_alloc_free_`` syscall.
pub struct SyscallState {
    /// Captured syscall invocations (name + payload summary) in the
    /// order they were called.  Use [`SyscallState::log_text`] to
    /// surface them.
    pub log: RefCell<Vec<SyscallLogEntry>>,
    /// Bump-allocator pointer for legacy ``sol_alloc_free_``.  The
    /// on-chain runtime initialises this to the *top* of the heap
    /// region and grows downward; we mirror that so a program that
    /// alternates between the program-side ``BumpAllocator`` and the
    /// syscall path doesn't collide with itself.
    pub bump_pos: RefCell<u64>,
    /// Heap base / length -- copied from the recorder's
    /// ``ebpf::MM_HEAP_START`` region so syscall handlers don't have
    /// to look up the region by index every call.
    pub heap_start: u64,
    pub heap_len: u64,
    /// Guest memory written by each syscall invocation, index-aligned
    /// with ``log`` (one entry per invocation, empty when the syscall
    /// wrote nothing).  Each write is ``(vm_addr, bytes_now_there)``.
    /// The source-level recorder replays these, together with the
    /// program's own store instructions, to know the contents of guest
    /// memory at every step.
    pub mem_writes: RefCell<Vec<Vec<(u64, Vec<u8>)>>>,
}

/// Single entry in the syscall log.  Captures only what's cheap to
/// surface; payloads that require VM-side memory reads are
/// best-effort stringified (utf8 lossy for ``sol_log_``, hex for
/// binary blobs).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SyscallLogEntry {
    pub name: String,
    pub payload: String,
}

impl SyscallState {
    pub fn new(heap_start: u64, heap_len: u64) -> Self {
        Self {
            log: RefCell::new(Vec::new()),
            // Bump pointer grows downward from the heap top -- matches
            // ``solana_program_entrypoint::BumpAllocator``'s convention.
            bump_pos: RefCell::new(heap_start.saturating_add(heap_len)),
            heap_start,
            heap_len,
            mem_writes: RefCell::new(Vec::new()),
        }
    }

    /// Snapshot of the syscall log as a vector of ``name(payload)``
    /// strings -- used by unit tests and the executor's diagnostic
    /// printout.
    pub fn log_text(&self) -> Vec<String> {
        self.log
            .borrow()
            .iter()
            .map(|e| format!("{}({})", e.name, e.payload))
            .collect()
    }

    /// Push an entry without locking the caller into ``RefCell`` borrow
    /// rules.  All syscall handlers in this module use this helper.
    fn push(&self, name: &str, payload: String) {
        self.log.borrow_mut().push(SyscallLogEntry {
            name: name.to_string(),
            payload,
        });
        self.mem_writes.borrow_mut().push(Vec::new());
    }

    /// Record that the syscall currently executing (the latest
    /// ``push``ed one) left ``bytes`` at ``vm_addr``.
    fn record_write(&self, vm_addr: u64, bytes: &[u8]) {
        if let Some(writes) = self.mem_writes.borrow_mut().last_mut() {
            writes.push((vm_addr, bytes.to_vec()));
        }
    }
}

/// Convenience trait implemented by the recorder's ``ContextObject``
/// (and any test stand-ins) so the generic syscalls in this module
/// can reach the shared syscall state.
pub trait HasSyscallState {
    fn syscall_state(&self) -> &SyscallState;
}

// ---------------------------------------------------------------------------
// Helpers
// ---------------------------------------------------------------------------

/// Read ``len`` bytes from the program's virtual address space.
///
/// The on-chain runtime uses the equivalent of ``translate_slice<u8>``
/// in agave; we go through ``MemoryMapping::map(AccessType::Load, ..)``
/// which performs the same address-range validation and returns the
/// raw host pointer.  On failure (bad address, region overrun) we
/// surface ``EbpfError::AccessViolation`` so the VM halts the
/// program -- mirroring the on-chain semantics where syscalls that
/// can't read their inputs fault the program.
fn read_slice(
    memory_mapping: &MemoryMapping,
    vm_addr: u64,
    len: u64,
) -> Result<Vec<u8>, Box<dyn std::error::Error>> {
    if len == 0 {
        return Ok(Vec::new());
    }
    match memory_mapping.map(AccessType::Load, vm_addr, len) {
        solana_sbpf::error::ProgramResult::Ok(host_addr) => {
            let slice = unsafe { std::slice::from_raw_parts(host_addr as *const u8, len as usize) };
            Ok(slice.to_vec())
        }
        solana_sbpf::error::ProgramResult::Err(e) => Err(Box::new(e)),
    }
}

/// agave's syscall cost table, at its defaults: what the runtime charges
/// each syscall (``SVMTransactionExecutionCost::default()``, the table
/// agave executes programs with).  Every handler below charges from it
/// through [`charge`] or [`charge_mem_op`], so the units a program sees
/// left (``sol_log_compute_units_``) and where it runs out of them are
/// the runtime's.
fn cost() -> &'static SVMTransactionExecutionCost {
    static COST: OnceLock<SVMTransactionExecutionCost> = OnceLock::new();
    COST.get_or_init(SVMTransactionExecutionCost::default)
}

/// agave's ``sha256_max_slices``: the most slices one ``sol_sha256`` call
/// may hash.
fn sha256_max_slices() -> u64 {
    SVMTransactionExecutionBudget::new_with_defaults(false).sha256_max_slices
}

/// What agave's ``mem_op_consume`` charges a mem op over ``n`` bytes: the
/// mem-op base cost, or one unit per ``cpi_bytes_per_unit`` bytes when
/// that is more.
fn charge_mem_op(
    ctx: &mut crate::executor::RecorderContext,
    n: u64,
) -> Result<(), Box<dyn std::error::Error>> {
    let cost = cost();
    charge(
        ctx,
        cost.mem_op_base_cost
            .max(n.checked_div(cost.cpi_bytes_per_unit).unwrap_or(u64::MAX)),
    )
}

/// A syscall error with agave's name for it.
fn syscall_error(message: &str) -> Box<dyn std::error::Error> {
    Box::new(EbpfError::SyscallError(Box::new(std::io::Error::other(
        message.to_string(),
    ))))
}

/// Charge `amount` compute units, failing the syscall (and so the
/// program) when fewer remain, as agave's ``consume_compute_meter`` does.
fn charge(
    ctx: &mut crate::executor::RecorderContext,
    amount: u64,
) -> Result<(), Box<dyn std::error::Error>> {
    let remaining = ContextObject::get_remaining(ctx);
    ContextObject::consume(ctx, amount);
    if amount > remaining {
        return Err(syscall_error("ComputationalBudgetExceeded"));
    }
    Ok(())
}

// ---------------------------------------------------------------------------
// Syscall declarations
// ---------------------------------------------------------------------------

declare_builtin_function!(
    /// ``abort()`` — halt the program unconditionally.  On-chain this
    /// is the immediate target of Rust's ``::core::intrinsics::abort``
    /// and the panic handler's last-ditch exit.  We halt with a typed
    /// error so the recorder's diagnostic output names it explicitly
    /// rather than the generic ``UnsupportedInstruction`` (which is
    /// what an *unregistered* abort would surface as).
    SyscallAbort,
    fn rust(
        ctx: &mut crate::executor::RecorderContext,
        _a: u64,
        _b: u64,
        _c: u64,
        _d: u64,
        _e: u64,
    ) -> Result<u64, Box<dyn std::error::Error>> {
        ctx.syscall_state().push("abort", String::new());
        Err(Box::new(EbpfError::SyscallError(Box::new(
            std::io::Error::other("program called abort()"),
        ))))
    }
);

declare_builtin_function!(
    /// ``sol_panic_(file_ptr, file_len, line, column)`` -- read the
    /// panic file path out of the program's memory, log it, halt.
    /// Solana-side this is the target of
    /// ``custom_panic_default!()``'s panic handler.
    SyscallSolPanic,
    fn rust(
        ctx: &mut crate::executor::RecorderContext,
        file_ptr: u64,
        file_len: u64,
        line: u64,
        column: u64,
        _e: u64,
    ) -> Result<u64, Box<dyn std::error::Error>> {
        // agave charges the length of the file name, and no base cost.
        charge(ctx, file_len)?;
        // As in agave, an unreadable or non-UTF-8 file name faults the
        // program instead of panicking it.
        let file = String::from_utf8(read_slice(&ctx.memory_mapping, file_ptr, file_len)?)
            .map_err(|_| syscall_error("InvalidString"))?;
        ctx.syscall_state().push(
            "sol_panic_",
            format!("{file}:{line}:{column}"),
        );
        Err(Box::new(EbpfError::SyscallError(Box::new(
            std::io::Error::other(format!("program panicked at {file}:{line}:{column}")),
        ))))
    }
);

declare_builtin_function!(
    /// ``sol_log_(msg_ptr, msg_len)`` -- read the message from the
    /// program's memory, capture it in the syscall log.  This is the
    /// syscall ``msg!(..)`` ultimately lowers to and the one a typical
    /// non-CPI Solana program calls most often.
    SyscallSolLog,
    fn rust(
        ctx: &mut crate::executor::RecorderContext,
        msg_ptr: u64,
        msg_len: u64,
        _c: u64,
        _d: u64,
        _e: u64,
    ) -> Result<u64, Box<dyn std::error::Error>> {
        charge(ctx, cost().syscall_base_cost.max(msg_len))?;
        // As in agave, a message that is not UTF-8 faults the program.
        let text = String::from_utf8(read_slice(&ctx.memory_mapping, msg_ptr, msg_len)?)
            .map_err(|_| syscall_error("InvalidString"))?;
        ctx.syscall_state().push("sol_log_", text);
        Ok(0)
    }
);

declare_builtin_function!(
    /// ``sol_log_64_(arg1, arg2, arg3, arg4, arg5)`` -- log up to five
    /// u64 values.  Used by ``msg!("0x{:x}", n)`` shortcuts and
    /// debug helpers.
    SyscallSolLog64,
    fn rust(
        ctx: &mut crate::executor::RecorderContext,
        a: u64,
        b: u64,
        c: u64,
        d: u64,
        e: u64,
    ) -> Result<u64, Box<dyn std::error::Error>> {
        charge(ctx, cost().log_64_units)?;
        // The runtime's own rendering of the five values.
        ctx.syscall_state().push(
            "sol_log_64_",
            format!("{a:#x}, {b:#x}, {c:#x}, {d:#x}, {e:#x}"),
        );
        Ok(0)
    }
);

declare_builtin_function!(
    /// ``sol_log_pubkey(pubkey_ptr)`` -- read 32 bytes from
    /// ``pubkey_ptr`` and log them in base58, as the runtime does.  A key
    /// outside the program's memory faults the program, as on chain.
    SyscallSolLogPubkey,
    fn rust(
        ctx: &mut crate::executor::RecorderContext,
        pubkey_ptr: u64,
        _b: u64,
        _c: u64,
        _d: u64,
        _e: u64,
    ) -> Result<u64, Box<dyn std::error::Error>> {
        charge(ctx, cost().log_pubkey_units)?;
        let bytes = read_slice(&ctx.memory_mapping, pubkey_ptr, 32)?;
        ctx.syscall_state().push(
            "sol_log_pubkey",
            crate::account_decoder::bs58_encode(&bytes),
        );
        Ok(0)
    }
);

declare_builtin_function!(
    /// ``sol_log_compute_units_()`` -- log the compute units the VM
    /// has left (``compute_units_remaining=<n>``), after charging the
    /// syscall base cost as agave does.
    SyscallSolLogComputeUnits,
    fn rust(
        ctx: &mut crate::executor::RecorderContext,
        _a: u64,
        _b: u64,
        _c: u64,
        _d: u64,
        _e: u64,
    ) -> Result<u64, Box<dyn std::error::Error>> {
        charge(ctx, cost().syscall_base_cost)?;
        let remaining = ContextObject::get_remaining(ctx);
        ctx.syscall_state().push(
            "sol_log_compute_units_",
            format!("compute_units_remaining={remaining}"),
        );
        Ok(0)
    }
);

declare_builtin_function!(
    /// ``sol_log_data(fields_ptr, fields_len)`` -- log binary data.
    /// ``fields_ptr`` addresses ``fields_len`` slice descriptors (a
    /// ``&[&[u8]]``: a VM address and a length, 8 bytes each), as
    /// ``solana_program::log::sol_log_data`` passes them.  The payload is
    /// each field in base64, space-separated, which is how the runtime
    /// renders it in its ``Program data:`` log line.  A descriptor or a
    /// field outside the program's memory faults the program, as on chain.
    /// The call costs what agave charges, in agave's order: the syscall
    /// base cost, then (once the descriptors are readable) the base cost
    /// per field and one unit per logged byte.  A program that cannot pay
    /// fails with the budget exceeded before any field is copied, so the
    /// payload is bounded by the compute budget.
    SyscallSolLogData,
    fn rust(
        ctx: &mut crate::executor::RecorderContext,
        fields_ptr: u64,
        fields_len: u64,
        _c: u64,
        _d: u64,
        _e: u64,
    ) -> Result<u64, Box<dyn std::error::Error>> {
        use base64::Engine as _;
        let base = cost().syscall_base_cost;
        charge(ctx, base)?;
        let descriptors = read_slice(
            &ctx.memory_mapping,
            fields_ptr,
            fields_len.saturating_mul(16),
        )?;
        charge(ctx, base.saturating_mul(fields_len))?;
        let descriptors: Vec<(u64, u64)> = descriptors
            .chunks_exact(16)
            .map(|d| {
                (
                    u64::from_le_bytes(d[..8].try_into().unwrap()),
                    u64::from_le_bytes(d[8..].try_into().unwrap()),
                )
            })
            .collect();
        let total = descriptors
            .iter()
            .fold(0u64, |total, (_, len)| total.saturating_add(*len));
        charge(ctx, total)?;
        let mut fields = Vec::with_capacity(descriptors.len());
        for (addr, len) in descriptors {
            let field = read_slice(&ctx.memory_mapping, addr, len)?;
            fields.push(base64::engine::general_purpose::STANDARD.encode(field));
        }
        ctx.syscall_state().push("sol_log_data", fields.join(" "));
        Ok(0)
    }
);

declare_builtin_function!(
    /// ``sol_memcpy_(dst, src, n)`` -- byte copy between two virtual
    /// addresses.  Overlapping ranges fail the program with
    /// ``CopyOverlapping``, as on chain (after the charge, as there);
    /// programs that need an overlap-safe copy call ``sol_memmove_``.
    SyscallSolMemcpy,
    fn rust(
        ctx: &mut crate::executor::RecorderContext,
        dst_addr: u64,
        src_addr: u64,
        n: u64,
        _d: u64,
        _e: u64,
    ) -> Result<u64, Box<dyn std::error::Error>> {
        ctx.syscall_state().push(
            "sol_memcpy_",
            format!("dst={dst_addr:#x} src={src_addr:#x} n={n}"),
        );
        charge_mem_op(ctx, n)?;
        let overlapping = if src_addr > dst_addr {
            src_addr.saturating_sub(dst_addr) < n
        } else {
            dst_addr.saturating_sub(src_addr) < n
        };
        if overlapping {
            return Err(syscall_error("CopyOverlapping"));
        }
        if n == 0 {
            return Ok(0);
        }
        let src_host = match ctx.memory_mapping.map(AccessType::Load, src_addr, n) {
            solana_sbpf::error::ProgramResult::Ok(a) => a,
            solana_sbpf::error::ProgramResult::Err(e) => return Err(Box::new(e)),
        };
        let dst_host = match ctx.memory_mapping.map(AccessType::Store, dst_addr, n) {
            solana_sbpf::error::ProgramResult::Ok(a) => a,
            solana_sbpf::error::ProgramResult::Err(e) => return Err(Box::new(e)),
        };
        // The VM ranges do not overlap; their host ranges might still
        // (two regions can share host memory), so copy as memmove does.
        unsafe {
            std::ptr::copy(src_host as *const u8, dst_host as *mut u8, n as usize);
        }
        let written = unsafe { std::slice::from_raw_parts(dst_host as *const u8, n as usize) };
        ctx.syscall_state().record_write(dst_addr, written);
        Ok(0)
    }
);

declare_builtin_function!(
    /// ``sol_memmove_(dst, src, n)`` -- overlap-safe byte copy.
    SyscallSolMemmove,
    fn rust(
        ctx: &mut crate::executor::RecorderContext,
        dst_addr: u64,
        src_addr: u64,
        n: u64,
        _d: u64,
        _e: u64,
    ) -> Result<u64, Box<dyn std::error::Error>> {
        ctx.syscall_state().push(
            "sol_memmove_",
            format!("dst={dst_addr:#x} src={src_addr:#x} n={n}"),
        );
        charge_mem_op(ctx, n)?;
        if n == 0 {
            return Ok(0);
        }
        let src_host = match ctx.memory_mapping.map(AccessType::Load, src_addr, n) {
            solana_sbpf::error::ProgramResult::Ok(a) => a,
            solana_sbpf::error::ProgramResult::Err(e) => return Err(Box::new(e)),
        };
        let dst_host = match ctx.memory_mapping.map(AccessType::Store, dst_addr, n) {
            solana_sbpf::error::ProgramResult::Ok(a) => a,
            solana_sbpf::error::ProgramResult::Err(e) => return Err(Box::new(e)),
        };
        unsafe {
            std::ptr::copy(src_host as *const u8, dst_host as *mut u8, n as usize);
        }
        let written = unsafe { std::slice::from_raw_parts(dst_host as *const u8, n as usize) };
        ctx.syscall_state().record_write(dst_addr, written);
        Ok(0)
    }
);

declare_builtin_function!(
    /// ``sol_memset_(dst, val, n)`` -- fill ``n`` bytes at ``dst`` with
    /// the low byte of ``val``.
    SyscallSolMemset,
    fn rust(
        ctx: &mut crate::executor::RecorderContext,
        dst_addr: u64,
        val: u64,
        n: u64,
        _d: u64,
        _e: u64,
    ) -> Result<u64, Box<dyn std::error::Error>> {
        ctx.syscall_state().push(
            "sol_memset_",
            format!("dst={dst_addr:#x} val={val:#x} n={n}"),
        );
        charge_mem_op(ctx, n)?;
        if n == 0 {
            return Ok(0);
        }
        let dst_host = match ctx.memory_mapping.map(AccessType::Store, dst_addr, n) {
            solana_sbpf::error::ProgramResult::Ok(a) => a,
            solana_sbpf::error::ProgramResult::Err(e) => return Err(Box::new(e)),
        };
        unsafe {
            std::ptr::write_bytes(dst_host as *mut u8, val as u8, n as usize);
        }
        ctx.syscall_state()
            .record_write(dst_addr, &vec![val as u8; n as usize]);
        Ok(0)
    }
);

declare_builtin_function!(
    /// ``sol_memcmp_(s1, s2, n, result_ptr)`` -- compare ``n`` bytes and
    /// store at ``result_ptr`` what the runtime stores: the difference of
    /// the first two unequal bytes (``s1[i] - s2[i]``), or 0.
    SyscallSolMemcmp,
    fn rust(
        ctx: &mut crate::executor::RecorderContext,
        s1_addr: u64,
        s2_addr: u64,
        n: u64,
        result_addr: u64,
        _e: u64,
    ) -> Result<u64, Box<dyn std::error::Error>> {
        ctx.syscall_state().push(
            "sol_memcmp_",
            format!("s1={s1_addr:#x} s2={s2_addr:#x} n={n}"),
        );
        charge_mem_op(ctx, n)?;
        let cmp_val: i32 = if n == 0 {
            0
        } else {
            let s1_host = match ctx.memory_mapping.map(AccessType::Load, s1_addr, n) {
                solana_sbpf::error::ProgramResult::Ok(a) => a,
                solana_sbpf::error::ProgramResult::Err(e) => return Err(Box::new(e)),
            };
            let s2_host = match ctx.memory_mapping.map(AccessType::Load, s2_addr, n) {
                solana_sbpf::error::ProgramResult::Ok(a) => a,
                solana_sbpf::error::ProgramResult::Err(e) => return Err(Box::new(e)),
            };
            let a = unsafe { std::slice::from_raw_parts(s1_host as *const u8, n as usize) };
            let b = unsafe { std::slice::from_raw_parts(s2_host as *const u8, n as usize) };
            a.iter()
                .zip(b)
                .find(|(x, y)| x != y)
                .map_or(0, |(x, y)| i32::from(*x) - i32::from(*y))
        };
        let result_host = match ctx
            .memory_mapping
            .map(AccessType::Store, result_addr, 4)
        {
            solana_sbpf::error::ProgramResult::Ok(a) => a,
            solana_sbpf::error::ProgramResult::Err(e) => return Err(Box::new(e)),
        };
        unsafe {
            std::ptr::write_unaligned(result_host as *mut i32, cmp_val);
        }
        ctx.syscall_state()
            .record_write(result_addr, &cmp_val.to_le_bytes());
        Ok(0)
    }
);

declare_builtin_function!(
    /// ``sol_alloc_free_(size, free_addr)`` -- legacy heap allocator
    /// syscall.  Modern Solana programs ship their own
    /// ``BumpAllocator`` via ``custom_heap_default!()`` and never
    /// reach this syscall, but a handler is registered so a program
    /// that *does* use it (or links against a crate that does)
    /// doesn't UnsupportedInstruction.
    ///
    /// Semantics mirror agave's ``BpfAllocator``:
    ///   * ``free_addr != 0`` -> free (no-op for bump alloc), returns 0.
    ///   * ``free_addr == 0`` -> bump-allocate ``size`` bytes from the
    ///     top of the heap, return the virtual address (or 0 on OOM).
    SyscallSolAllocFree,
    fn rust(
        ctx: &mut crate::executor::RecorderContext,
        size: u64,
        free_addr: u64,
        _c: u64,
        _d: u64,
        _e: u64,
    ) -> Result<u64, Box<dyn std::error::Error>> {
        ctx.syscall_state().push(
            "sol_alloc_free_",
            format!("size={size} free={free_addr:#x}"),
        );
        if free_addr != 0 {
            return Ok(0);
        }
        let state = ctx.syscall_state();
        let mut pos = state.bump_pos.borrow_mut();
        // 8-byte alignment matches agave's BpfAllocator default.
        let aligned = pos.saturating_sub(size) & !7u64;
        if aligned < state.heap_start.saturating_add(8) {
            return Ok(0); // OOM
        }
        *pos = aligned;
        Ok(aligned)
    }
);

declare_builtin_function!(
    /// ``sol_sha256(vals_ptr, vals_len, result_ptr)`` -- SHA-256 of the
    /// concatenation of ``vals_len`` byte slices (``&[&[u8]]`` descriptors
    /// at ``vals_ptr``, as ``solana_program::hash::hashv`` passes them),
    /// written to the 32 bytes at ``result_ptr``.  Charged as agave
    /// charges it, in its order: more than ``sha256_max_slices`` slices
    /// fail with ``TooManySlices`` before any charge; then the base cost;
    /// then, per slice once it is readable, the mem-op base cost or
    /// ``sha256_byte_cost`` per two bytes, whichever is more.
    SyscallSolSha256,
    fn rust(
        ctx: &mut crate::executor::RecorderContext,
        vals_addr: u64,
        vals_len: u64,
        result_addr: u64,
        _d: u64,
        _e: u64,
    ) -> Result<u64, Box<dyn std::error::Error>> {
        use sha2::Digest as _;
        if vals_len > sha256_max_slices() {
            return Err(syscall_error("TooManySlices"));
        }
        let cost = cost();
        charge(ctx, cost.sha256_base_cost)?;
        if let solana_sbpf::error::ProgramResult::Err(e) =
            ctx.memory_mapping.map(AccessType::Store, result_addr, 32)
        {
            return Err(Box::new(e));
        }
        let mut hasher = sha2::Sha256::new();
        if vals_len > 0 {
            let descriptors =
                read_slice(&ctx.memory_mapping, vals_addr, vals_len.saturating_mul(16))?;
            for d in descriptors.chunks_exact(16) {
                let addr = u64::from_le_bytes(d[..8].try_into().unwrap());
                let len = u64::from_le_bytes(d[8..].try_into().unwrap());
                let bytes = read_slice(&ctx.memory_mapping, addr, len)?;
                charge(
                    ctx,
                    cost.mem_op_base_cost
                        .max(cost.sha256_byte_cost.saturating_mul(len / 2)),
                )?;
                hasher.update(&bytes);
            }
        }
        let digest = hasher.finalize();
        let result_host = match ctx.memory_mapping.map(AccessType::Store, result_addr, 32) {
            solana_sbpf::error::ProgramResult::Ok(a) => a,
            solana_sbpf::error::ProgramResult::Err(e) => return Err(Box::new(e)),
        };
        unsafe {
            std::ptr::copy_nonoverlapping(digest.as_ptr(), result_host as *mut u8, 32);
        }
        let state = ctx.syscall_state();
        state.push(
            "sol_sha256",
            digest.iter().map(|b| format!("{b:02x}")).collect(),
        );
        state.record_write(result_addr, &digest);
        Ok(0)
    }
);

/// The seeds of a program-address syscall: ``seeds_len`` ``&[u8]``
/// descriptors at ``seeds_addr``, with agave's limits (at most
/// ``MAX_SEEDS`` seeds of at most ``MAX_SEED_LEN`` bytes, else
/// ``BadSeeds``), and the 32-byte program id at ``program_id_addr``.
fn read_seeds_and_program_id(
    memory_mapping: &MemoryMapping,
    seeds_addr: u64,
    seeds_len: u64,
    program_id_addr: u64,
) -> Result<(Vec<Vec<u8>>, solana_address::Address), Box<dyn std::error::Error>> {
    let descriptors = read_slice(memory_mapping, seeds_addr, seeds_len.saturating_mul(16))?;
    if seeds_len > solana_address::MAX_SEEDS as u64 {
        return Err(syscall_error("BadSeeds(MaxSeedLengthExceeded)"));
    }
    let mut seeds = Vec::with_capacity(descriptors.len() / 16);
    for d in descriptors.chunks_exact(16) {
        let addr = u64::from_le_bytes(d[..8].try_into().unwrap());
        let len = u64::from_le_bytes(d[8..].try_into().unwrap());
        if len > solana_address::MAX_SEED_LEN as u64 {
            return Err(syscall_error("BadSeeds(MaxSeedLengthExceeded)"));
        }
        seeds.push(read_slice(memory_mapping, addr, len)?);
    }
    let program_id: [u8; 32] = read_slice(memory_mapping, program_id_addr, 32)?
        .try_into()
        .expect("32 bytes read");
    Ok((seeds, solana_address::Address::new_from_array(program_id)))
}

/// Write ``bytes`` at ``vm_addr`` in the program's memory and note the
/// write for the recorder's shadow memory, against the syscall last
/// ``push``ed (so push the syscall's log entry first).
fn write_bytes(
    ctx: &mut crate::executor::RecorderContext,
    vm_addr: u64,
    bytes: &[u8],
) -> Result<(), Box<dyn std::error::Error>> {
    let host = match ctx
        .memory_mapping
        .map(AccessType::Store, vm_addr, bytes.len() as u64)
    {
        solana_sbpf::error::ProgramResult::Ok(a) => a,
        solana_sbpf::error::ProgramResult::Err(e) => return Err(Box::new(e)),
    };
    unsafe {
        std::ptr::copy_nonoverlapping(bytes.as_ptr(), host as *mut u8, bytes.len());
    }
    ctx.syscall_state().record_write(vm_addr, bytes);
    Ok(())
}

declare_builtin_function!(
    /// ``sol_create_program_address(seeds_ptr, seeds_len, program_id_ptr,
    /// address_ptr)`` -- the program-derived address of the seeds, written
    /// to ``address_ptr``; returns 1 when the seeds give a point on the
    /// curve (no PDA).  Charged ``create_program_address_units``, as agave.
    SyscallSolCreateProgramAddress,
    fn rust(
        ctx: &mut crate::executor::RecorderContext,
        seeds_addr: u64,
        seeds_len: u64,
        program_id_addr: u64,
        address_addr: u64,
        _e: u64,
    ) -> Result<u64, Box<dyn std::error::Error>> {
        charge(ctx, cost().create_program_address_units)?;
        let (seeds, program_id) =
            read_seeds_and_program_id(&ctx.memory_mapping, seeds_addr, seeds_len, program_id_addr)?;
        let seeds: Vec<&[u8]> = seeds.iter().map(Vec::as_slice).collect();
        let Ok(address) = solana_address::Address::create_program_address(&seeds, &program_id)
        else {
            ctx.syscall_state()
                .push("sol_create_program_address", "no address".to_string());
            return Ok(1);
        };
        ctx.syscall_state().push(
            "sol_create_program_address",
            crate::account_decoder::bs58_encode(address.as_ref()),
        );
        write_bytes(ctx, address_addr, address.as_ref())?;
        Ok(0)
    }
);

declare_builtin_function!(
    /// ``sol_try_find_program_address(seeds_ptr, seeds_len,
    /// program_id_ptr, address_ptr, bump_ptr)`` -- the first bump, from 255
    /// down, whose seeds give a program-derived address; the address and
    /// the bump are written to ``address_ptr`` and ``bump_ptr``.  As in
    /// agave, each failed bump costs ``create_program_address_units``
    /// again, and 1 is returned when no bump works.
    SyscallSolTryFindProgramAddress,
    fn rust(
        ctx: &mut crate::executor::RecorderContext,
        seeds_addr: u64,
        seeds_len: u64,
        program_id_addr: u64,
        address_addr: u64,
        bump_addr: u64,
    ) -> Result<u64, Box<dyn std::error::Error>> {
        let units = cost().create_program_address_units;
        charge(ctx, units)?;
        let (seeds, program_id) =
            read_seeds_and_program_id(&ctx.memory_mapping, seeds_addr, seeds_len, program_id_addr)?;
        let mut bump = [u8::MAX];
        for _ in 0..u8::MAX {
            let mut with_bump: Vec<&[u8]> = seeds.iter().map(Vec::as_slice).collect();
            with_bump.push(&bump);
            if let Ok(address) =
                solana_address::Address::create_program_address(&with_bump, &program_id)
            {
                ctx.syscall_state().push(
                    "sol_try_find_program_address",
                    format!(
                        "{} bump={}",
                        crate::account_decoder::bs58_encode(address.as_ref()),
                        bump[0]
                    ),
                );
                // Both outputs must be writable before either is written.
                for (addr, len) in [(bump_addr, 1), (address_addr, 32)] {
                    if let solana_sbpf::error::ProgramResult::Err(e) =
                        ctx.memory_mapping.map(AccessType::Store, addr, len)
                    {
                        return Err(Box::new(e));
                    }
                }
                write_bytes(ctx, bump_addr, &bump)?;
                write_bytes(ctx, address_addr, address.as_ref())?;
                return Ok(0);
            }
            bump[0] = bump[0].saturating_sub(1);
            charge(ctx, units)?;
        }
        ctx.syscall_state()
            .push("sol_try_find_program_address", "no bump".to_string());
        Ok(1)
    }
);

declare_builtin_function!(
    /// ``sol_invoke_signed_rust(instruction_ptr, account_infos_ptr,
    /// account_infos_len, signers_seeds_ptr, signers_seeds_len)`` -- a
    /// cross-program invocation.  ``record`` runs one program with no
    /// ledger, so it cannot run the callee: the handler charges agave's
    /// ``invoke_units``, records the instruction (callee program id, its
    /// accounts with signer/writable flags, its data in hex, which starts
    /// with the callee's instruction discriminator) and stops the program
    /// with an error saying the invocation was not executed.  It never
    /// pretends the callee succeeded.  (Replaying a transaction follows
    /// the callee in agave's own runtime.)
    SyscallSolInvokeSignedRust,
    fn rust(
        ctx: &mut crate::executor::RecorderContext,
        instruction_addr: u64,
        _account_infos_addr: u64,
        _account_infos_len: u64,
        _signers_seeds_addr: u64,
        signers_seeds_len: u64,
    ) -> Result<u64, Box<dyn std::error::Error>> {
        charge(ctx, cost().invoke_units)?;
        // `StableInstruction`: accounts and data as (addr, cap, len)
        // vectors, then the 32-byte program id.
        let ix = read_slice(&ctx.memory_mapping, instruction_addr, 80)?;
        let word = |i: usize| u64::from_le_bytes(ix[8 * i..8 * i + 8].try_into().unwrap());
        let (accounts_addr, accounts_len) = (word(0), word(2));
        let (data_addr, data_len) = (word(3), word(5));
        let program_id = &ix[48..80];
        // `AccountMeta`: the 32-byte key, `is_signer`, `is_writable`.
        let metas = read_slice(
            &ctx.memory_mapping,
            accounts_addr,
            accounts_len.saturating_mul(34),
        )?;
        let data = read_slice(&ctx.memory_mapping, data_addr, data_len)?;
        let accounts: Vec<String> = metas
            .chunks_exact(34)
            .map(|m| {
                let flags = match (m[32] != 0, m[33] != 0) {
                    (true, true) => ":signer:writable",
                    (true, false) => ":signer",
                    (false, true) => ":writable",
                    (false, false) => "",
                };
                format!("{}{flags}", crate::account_decoder::bs58_encode(&m[..32]))
            })
            .collect();
        let program = crate::account_decoder::bs58_encode(program_id);
        ctx.syscall_state().push(
            "sol_invoke_signed_rust",
            format!(
                "program={program} accounts=[{}] data={} signer_seeds={signers_seeds_len}",
                accounts.join(","),
                data.iter().map(|b| format!("{b:02x}")).collect::<String>()
            ),
        );
        Err(syscall_error(&format!(
            "cross-program invocation of {program} not executed: `record` runs one program \
             without a ledger; replay a transaction to follow the callee"
        )))
    }
);

// ---------------------------------------------------------------------------
// Registration
// ---------------------------------------------------------------------------

/// Register the recorder's syscall handlers on the supplied loader.
///
/// Called once during ``execute_with_tracing``.  Each entry maps the
/// on-chain syscall *name* (the string ``ebpf::hash_symbol_name``
/// hashes to produce the ``CALL_IMM`` operand) to the corresponding
/// handler declared above.  The hash is what the program's compiled
/// ELF embeds in its ``call <imm>`` instructions; matching names
/// means the recorder VM sees the same hashes the on-chain runtime
/// does and dispatches to our handlers.
///
/// Returns the loader for chained use.
pub fn register(
    mut loader: BuiltinProgram<crate::executor::RecorderContext>,
) -> Result<BuiltinProgram<crate::executor::RecorderContext>, ElfError> {
    SyscallAbort::register(&mut loader, "abort")?;
    SyscallSolPanic::register(&mut loader, "sol_panic_")?;
    SyscallSolLog::register(&mut loader, "sol_log_")?;
    SyscallSolLog64::register(&mut loader, "sol_log_64_")?;
    SyscallSolLogPubkey::register(&mut loader, "sol_log_pubkey")?;
    SyscallSolLogComputeUnits::register(&mut loader, "sol_log_compute_units_")?;
    SyscallSolLogData::register(&mut loader, "sol_log_data")?;
    SyscallSolMemcpy::register(&mut loader, "sol_memcpy_")?;
    SyscallSolMemmove::register(&mut loader, "sol_memmove_")?;
    SyscallSolMemset::register(&mut loader, "sol_memset_")?;
    SyscallSolMemcmp::register(&mut loader, "sol_memcmp_")?;
    SyscallSolAllocFree::register(&mut loader, "sol_alloc_free_")?;
    SyscallSolSha256::register(&mut loader, "sol_sha256")?;
    SyscallSolCreateProgramAddress::register(&mut loader, "sol_create_program_address")?;
    SyscallSolTryFindProgramAddress::register(&mut loader, "sol_try_find_program_address")?;
    SyscallSolInvokeSignedRust::register(&mut loader, "sol_invoke_signed_rust")?;
    Ok(loader)
}

#[cfg(test)]
mod tests {
    use super::*;
    use solana_sbpf::{
        assembler::assemble,
        ebpf,
        program::{BuiltinProgram, SBPFVersion},
        vm::Config,
    };
    use std::sync::Arc;

    /// ``register()`` succeeds for the canonical syscall set without
    /// duplicate-name errors (regression test against accidentally
    /// listing the same syscall twice in [`register`]).
    #[test]
    fn register_populates_loader_without_collisions() {
        let config = Config::default();
        let loader = BuiltinProgram::<crate::executor::RecorderContext>::new_loader(config.clone());
        let loader = register(loader).expect("register should not error");
        let registry = loader.get_function_registry();
        // 16 syscalls declared above.
        assert_eq!(
            registry.iter().count(),
            16,
            "register should add exactly the 16 declared syscalls"
        );
        // Spot-check a few names by their hash.
        for name in ["sol_log_", "sol_panic_", "sol_memcpy_"] {
            let key = ebpf::hash_symbol_name(name.as_bytes());
            assert!(
                registry.lookup_by_key(key).is_some(),
                "syscall {name} must be in the registry under its hashed key"
            );
        }
    }

    /// End-to-end: assemble a tiny SBPF program that calls
    /// ``sol_log_``, drive it through the same VM setup
    /// ``execute_with_tracing`` uses (memory regions + interpreter),
    /// and verify (a) the program exits cleanly (Ok), (b) the
    /// syscall handler captured the call in the recorder's syscall
    /// log.
    ///
    /// This is the canonical reproduction of the cross-repo failure
    /// at run 27546133542.  Before [`super::register`] the call would
    /// abort with ``EbpfError::UnsupportedInstruction``; after, the
    /// trace completes and the syscall log shows the call was
    /// dispatched to our handler.
    #[test]
    fn assembled_program_calling_sol_log_runs_through_recorder_loader() {
        use solana_sbpf::{
            ebpf,
            error::ProgramResult,
            memory_region::{MemoryMapping, MemoryRegion},
            verifier::RequisiteVerifier,
            vm::EbpfVm,
        };

        // Hand-assembled SBPFv3: zero the args so ``sol_log_``'s
        // ``len=0`` early-return path skips the memory translation
        // (this keeps the test self-contained — no need to set up a
        // backed buffer in the program's VM memory for the message
        // string).
        let asm = "
            mov64 r1, 0
            mov64 r2, 0
            syscall sol_log_
            exit
        ";

        let config = Config {
            enable_register_tracing: true,
            enable_instruction_meter: true,
            enabled_sbpf_versions: SBPFVersion::V3..=SBPFVersion::V3,
            ..Config::default()
        };
        let loader = super::register(
            BuiltinProgram::<crate::executor::RecorderContext>::new_loader(config.clone()),
        )
        .expect("register should not error");
        let loader = Arc::new(loader);
        let executable = assemble::<crate::executor::RecorderContext>(asm, loader.clone())
            .expect("assemble should succeed");
        executable
            .verify::<RequisiteVerifier>()
            .expect("assembled program verifies");

        // Build the same memory regions ``execute_with_tracing`` uses,
        // so the test exercises identical setup minus the ELF load.
        let stack_size = config.stack_size();
        let mut stack = vec![0u8; stack_size];
        let heap_size = 32 * 1024;
        let mut heap = vec![0u8; heap_size];
        let mut input = vec![0u8; 48];

        let sbpf_version = executable.get_sbpf_version();
        let regions = vec![
            MemoryRegion::new_writable(&mut stack, ebpf::MM_STACK_START),
            MemoryRegion::new_writable(&mut heap, ebpf::MM_HEAP_START),
            MemoryRegion::new_writable(&mut input, ebpf::MM_INPUT_START),
        ];

        let mut context = crate::executor::RecorderContext::new_for_tests(
            1_000_000,
            &config,
            ebpf::MM_HEAP_START,
            heap_size as u64,
        );
        context.memory_mapping = MemoryMapping::new(regions, &config, sbpf_version).unwrap();

        let mut vm = EbpfVm::new(loader.clone(), sbpf_version, &mut context, stack_size);
        let mut mode = solana_sbpf::vm::ExecutionMode::Interpreted;
        let mut call_frames = vec![solana_sbpf::vm::CallFrame::default(); config.max_call_depth];
        let (_insn_count, result) = vm.execute_program(&executable, &mut mode, &mut call_frames);

        match result {
            ProgramResult::Ok(_) => {}
            other => panic!("expected Ok, got {other:?}"),
        }
        let log = context.syscall_state().log_text();
        assert!(
            log.iter().any(|e| e.starts_with("sol_log_(")),
            "syscall log should contain sol_log_ call; saw: {log:?}"
        );
    }

    /// Run `asm` (SBPFv3) with `input` mapped at the input region and
    /// `budget` compute units; the result and the syscall log.
    fn run_assembled(
        asm: &str,
        mut input: Vec<u8>,
        budget: u64,
    ) -> (solana_sbpf::error::ProgramResult, Vec<String>) {
        use solana_sbpf::{
            memory_region::{MemoryMapping, MemoryRegion},
            verifier::RequisiteVerifier,
            vm::EbpfVm,
        };
        let config = Config {
            enable_instruction_meter: true,
            enabled_sbpf_versions: SBPFVersion::V3..=SBPFVersion::V3,
            ..Config::default()
        };
        let loader = Arc::new(
            super::register(
                BuiltinProgram::<crate::executor::RecorderContext>::new_loader(config.clone()),
            )
            .expect("register should not error"),
        );
        let executable = assemble::<crate::executor::RecorderContext>(asm, loader.clone())
            .expect("assemble should succeed");
        executable
            .verify::<RequisiteVerifier>()
            .expect("assembled program verifies");
        let stack_size = config.stack_size();
        let mut stack = vec![0u8; stack_size];
        let heap_size = 32 * 1024;
        let mut heap = vec![0u8; heap_size];
        let sbpf_version = executable.get_sbpf_version();
        let regions = vec![
            MemoryRegion::new_writable(&mut stack, ebpf::MM_STACK_START),
            MemoryRegion::new_writable(&mut heap, ebpf::MM_HEAP_START),
            MemoryRegion::new_writable(&mut input, ebpf::MM_INPUT_START),
        ];
        let mut context = crate::executor::RecorderContext::new_for_tests(
            budget,
            &config,
            ebpf::MM_HEAP_START,
            heap_size as u64,
        );
        context.memory_mapping = MemoryMapping::new(regions, &config, sbpf_version).unwrap();
        let mut vm = EbpfVm::new(loader, sbpf_version, &mut context, stack_size);
        let mut mode = solana_sbpf::vm::ExecutionMode::Interpreted;
        let mut call_frames = vec![solana_sbpf::vm::CallFrame::default(); config.max_call_depth];
        let (_, result) = vm.execute_program(&executable, &mut mode, &mut call_frames);
        let log = context.syscall_state().log_text();
        (result, log)
    }

    /// `sol_log_data(input, fields.len())` with the `&[u8]` descriptors
    /// of `fields` at the start of the input region and their bytes
    /// after them.
    fn sol_log_data_program(fields: &[&[u8]]) -> (&'static str, Vec<u8>) {
        let mut input = vec![0u8; 16 * fields.len()];
        for (i, field) in fields.iter().enumerate() {
            let addr = ebpf::MM_INPUT_START + input.len() as u64;
            input[16 * i..16 * i + 8].copy_from_slice(&addr.to_le_bytes());
            input[16 * i + 8..16 * i + 16].copy_from_slice(&(field.len() as u64).to_le_bytes());
            input.extend_from_slice(field);
        }
        let asm = match fields.len() {
            1 => "lddw r1, 0x400000000\n mov64 r2, 1\n syscall sol_log_data\n exit",
            100 => "lddw r1, 0x400000000\n mov64 r2, 100\n syscall sol_log_data\n exit",
            n => panic!("no program for {n} fields"),
        };
        (asm, input)
    }

    fn budget_exceeded(result: &solana_sbpf::error::ProgramResult) -> bool {
        matches!(result, solana_sbpf::error::ProgramResult::Err(_))
            && format!("{result:?}").contains("ComputationalBudgetExceeded")
    }

    /// `sol_log_data` logs each field base64-encoded.
    #[test]
    fn sol_log_data_logs_fields_base64() {
        let (asm, input) = sol_log_data_program(&[b"event"]);
        let (result, log) = run_assembled(asm, input, 1_000_000);
        assert!(
            matches!(result, solana_sbpf::error::ProgramResult::Ok(_)),
            "{result:?}"
        );
        assert_eq!(log, ["sol_log_data(ZXZlbnQ=)"]);
    }

    /// One unit per logged byte: a 1000-byte field costs 1200 units with
    /// the base costs, so 1300 pays for it and 700 does not.
    #[test]
    fn sol_log_data_charges_per_byte() {
        let field = vec![7u8; 1000];
        let (asm, input) = sol_log_data_program(&[&field]);
        let (result, log) = run_assembled(asm, input.clone(), 1300);
        assert!(
            matches!(result, solana_sbpf::error::ProgramResult::Ok(_)),
            "1300 units pay for it: {result:?}"
        );
        assert_eq!(log.len(), 1);
        let (result, log) = run_assembled(asm, input, 700);
        assert!(budget_exceeded(&result), "700 units do not: {result:?}");
        assert!(log.is_empty(), "nothing is logged: {log:?}");
    }

    /// The base cost per field: 100 empty fields cost 10 100 units, so
    /// 11 000 pays for them and 5 000 does not.
    #[test]
    fn sol_log_data_charges_per_field() {
        let empty: Vec<&[u8]> = vec![&[]; 100];
        let (asm, input) = sol_log_data_program(&empty);
        let (result, log) = run_assembled(asm, input.clone(), 11_000);
        assert!(
            matches!(result, solana_sbpf::error::ProgramResult::Ok(_)),
            "11 000 units pay for it: {result:?}"
        );
        assert_eq!(log, [format!("sol_log_data({})", " ".repeat(99))]);
        let (result, log) = run_assembled(asm, input, 5_000);
        assert!(budget_exceeded(&result), "5 000 units do not: {result:?}");
        assert!(log.is_empty(), "nothing is logged: {log:?}");
    }

    /// `sol_log_` of bytes that are not UTF-8 faults the program with
    /// `InvalidString`, as in agave, and logs nothing.
    #[test]
    fn sol_log_rejects_invalid_utf8() {
        let asm = "lddw r1, 0x400000000\n mov64 r2, 2\n syscall sol_log_\n exit";
        let (result, log) = run_assembled(asm, vec![0xff, 0xfe], 1_000);
        assert!(failed_with(&result, "InvalidString"), "{result:?}");
        assert!(log.is_empty(), "{log:?}");
        let (result, log) = run_assembled(asm, b"ok".to_vec(), 1_000);
        assert!(
            matches!(result, solana_sbpf::error::ProgramResult::Ok(_)),
            "{result:?}"
        );
        assert_eq!(log, ["sol_log_(ok)"]);
    }

    fn failed_with(result: &solana_sbpf::error::ProgramResult, error: &str) -> bool {
        matches!(result, solana_sbpf::error::ProgramResult::Err(_))
            && format!("{result:?}").contains(error)
    }

    /// `sol_memcpy_` over overlapping ranges fails the program with
    /// `CopyOverlapping`, as on chain; adjacent ranges copy.
    #[test]
    fn sol_memcpy_rejects_overlapping_ranges() {
        let program = |src_offset: u32| {
            format!(
                "lddw r1, 0x400000000\n lddw r2, {:#x}\n mov64 r3, 8\n \
                 syscall sol_memcpy_\n exit",
                0x4_0000_0000u64 + u64::from(src_offset)
            )
        };
        let (result, _) = run_assembled(&program(4), vec![0u8; 16], 1_000);
        assert!(failed_with(&result, "CopyOverlapping"), "{result:?}");
        let (result, _) = run_assembled(&program(8), vec![0u8; 16], 1_000);
        assert!(
            matches!(result, solana_sbpf::error::ProgramResult::Ok(_)),
            "{result:?}"
        );
    }

    /// `sol_sha256` writes the SHA-256 of the concatenated slices to the
    /// result address and logs it.
    #[test]
    fn sol_sha256_hashes_the_slices() {
        use sha2::Digest as _;
        // One descriptor at 0, "abc" at 16, the 32-byte result at 32.
        let mut input = vec![0u8; 64];
        input[..8].copy_from_slice(&(ebpf::MM_INPUT_START + 16).to_le_bytes());
        input[8..16].copy_from_slice(&3u64.to_le_bytes());
        input[16..19].copy_from_slice(b"abc");
        let asm = "lddw r1, 0x400000000\n mov64 r2, 1\n lddw r3, 0x400000020\n \
                   syscall sol_sha256\n exit";
        let (result, log) = run_assembled(asm, input, 1_000);
        assert!(
            matches!(result, solana_sbpf::error::ProgramResult::Ok(_)),
            "{result:?}"
        );
        let expected: String = sha2::Sha256::digest(b"abc")
            .iter()
            .map(|b| format!("{b:02x}"))
            .collect();
        assert_eq!(log, [format!("sol_sha256({expected})")]);
    }

    /// More slices than agave's `sha256_max_slices` fail with
    /// `TooManySlices` before anything is charged: a budget too small for
    /// the base cost still reports the slice count, not the budget.
    #[test]
    fn sol_sha256_rejects_too_many_slices_before_charging() {
        let asm = format!(
            "lddw r1, 0x400000000\n mov64 r2, {}\n lddw r3, 0x400000000\n \
             syscall sol_sha256\n exit",
            sha256_max_slices() + 1
        );
        let (result, log) = run_assembled(&asm, vec![0u8; 64], 20);
        assert!(failed_with(&result, "TooManySlices"), "{result:?}");
        assert!(log.is_empty(), "{log:?}");
    }
}
