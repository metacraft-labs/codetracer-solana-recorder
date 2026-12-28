//! A disassembly listing of a loaded SBF executable, and the facts about each
//! program counter the trace writer needs.
//!
//! Deployed Solana programs are almost never shipped with DWARF, so the
//! position a step can honestly point at is the instruction itself. The
//! listing is that position space: one line per instruction, a label line at
//! every function the executable's own function registry names, and a map
//! from program counter to listing line. Nothing here is inferred from source
//! text; every name comes from the executable or the loader.

use std::collections::{BTreeMap, HashMap};
use std::sync::Arc;

use eyre::{Result, eyre};
use solana_program_runtime::invoke_context::Executable;
use solana_program_runtime::solana_sbpf::{disassembler, ebpf, static_analysis::CfgNode};
use solana_sbpf::program::BuiltinProgram;
use solana_sbpf::vm::Config;

use crate::executor::RecorderContext;

/// What an instruction does to control flow, as far as the trace writer cares.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Flow {
    Plain,
    /// `call imm` / `callx`: a call into this program's own code when the next
    /// executed instruction is not the following one, a syscall otherwise.
    Call {
        syscall: Option<String>,
    },
    /// `exit`: returns to the caller frame, or ends the invocation.
    Exit,
}

pub struct Listing {
    /// The listing text, one entry per line (1-based line N is `lines[N-1]`).
    pub lines: Vec<String>,
    /// Program counter (in instruction slots) -> 1-based listing line.
    pub pc_line: Vec<u32>,
    /// Program counter -> control-flow class.
    pub flow: HashMap<usize, Flow>,
    /// Function entry program counters, with the registry's name for each.
    pub functions: BTreeMap<usize, String>,
    /// The instruction set revision the executable was loaded as (`v0`..`v3`).
    pub sbpf_version: String,
}

/// One decoded instruction, independent of which SBPF crate loaded it.
struct DecodedInsn {
    width: usize,
    text: String,
    flow: Flow,
}

impl Listing {
    pub fn from_executable(executable: &Executable) -> Self {
        let (_vaddr, text) = executable.get_text_bytes();
        let registry = executable.get_function_registry();
        let loader = executable.get_loader();
        let version = executable.get_sbpf_version();
        let no_cfg: BTreeMap<usize, CfgNode> = BTreeMap::new();

        let mut functions = BTreeMap::new();
        for (_key, (name, pc)) in registry.iter() {
            functions.insert(pc, String::from_utf8_lossy(name).to_string());
        }

        Self::build(
            text,
            functions,
            format!("{version:?}"),
            |text, ptr, slots| {
                let mut insn = ebpf::get_insn_unchecked(text, ptr);
                let width = if insn.opc == ebpf::LD_DW_IMM && ptr + 1 < slots {
                    ebpf::augment_lddw_unchecked(text, &mut insn);
                    2
                } else {
                    1
                };
                let mut text_line = disassembler::disassemble_instruction(
                    &insn, ptr, &no_cfg, registry, loader, version,
                );
                if text_line.contains("[invalid]") {
                    let target = ptr as isize + insn.off as isize + 1;
                    text_line = text_line.replace("[invalid]", &format!("pc {target}"));
                }
                let flow = match insn.opc {
                    ebpf::CALL_IMM => {
                        let syscall = loader
                            .get_function_registry()
                            .lookup_by_key(insn.imm as u32)
                            .map(|(name, _)| String::from_utf8_lossy(name).to_string());
                        Flow::Call { syscall }
                    }
                    ebpf::CALL_REG => Flow::Call { syscall: None },
                    ebpf::EXIT => Flow::Exit,
                    _ => Flow::Plain,
                };
                DecodedInsn {
                    width,
                    text: text_line,
                    flow,
                }
            },
        )
    }

    /// Disassemble a standalone SBF ELF the same way the on-chain path does:
    /// one listing line per instruction, labelled with the executable's own
    /// function names. Used when the local recorder has no DWARF line table
    /// for an executed PC.
    ///
    /// A header-only or non-SBF ELF that the SBPF loader rejects still gets a
    /// listing: one line per `.text` slot, so every executed PC remains
    /// steppable.
    pub fn from_elf_bytes(elf_data: &[u8]) -> Result<Self> {
        match Self::from_sbf_elf(elf_data) {
            Ok(listing) => Ok(listing),
            Err(_) => Ok(Self::from_text_fallback(elf_data)),
        }
    }

    fn from_sbf_elf(elf_data: &[u8]) -> Result<Self> {
        let config = Config {
            enable_register_tracing: false,
            ..Config::default()
        };
        let mut loader = BuiltinProgram::<RecorderContext>::new_loader(config);
        loader = crate::syscalls::register(loader)
            .map_err(|e| eyre!("failed to register syscalls: {:?}", e))?;
        let loader = Arc::new(loader);
        let executable = solana_sbpf::elf::Executable::<RecorderContext>::load(elf_data, loader)
            .map_err(|e| eyre!("failed to load ELF for disassembly: {:?}", e))?;

        let (_vaddr, text) = executable.get_text_bytes();
        let registry = executable.get_function_registry();
        let loader = executable.get_loader();
        let version = executable.get_sbpf_version();
        let no_cfg: BTreeMap<usize, solana_sbpf::static_analysis::CfgNode> = BTreeMap::new();

        let mut functions = BTreeMap::new();
        for (_key, (name, pc)) in registry.iter() {
            functions.insert(pc, String::from_utf8_lossy(name).to_string());
        }

        Ok(Self::build(
            text,
            functions,
            format!("{version:?}"),
            |text, ptr, slots| {
                let mut insn = solana_sbpf::ebpf::get_insn_unchecked(text, ptr);
                let width = if insn.opc == solana_sbpf::ebpf::LD_DW_IMM && ptr + 1 < slots {
                    solana_sbpf::ebpf::augment_lddw_unchecked(text, &mut insn);
                    2
                } else {
                    1
                };
                let mut text_line = solana_sbpf::disassembler::disassemble_instruction(
                    &insn, ptr, &no_cfg, registry, loader, version,
                );
                if text_line.contains("[invalid]") {
                    let target = ptr as isize + insn.off as isize + 1;
                    text_line = text_line.replace("[invalid]", &format!("pc {target}"));
                }
                let flow = match insn.opc {
                    solana_sbpf::ebpf::CALL_IMM => {
                        let syscall = loader
                            .get_function_registry()
                            .lookup_by_key(insn.imm as u32)
                            .map(|(name, _)| String::from_utf8_lossy(name).to_string());
                        Flow::Call { syscall }
                    }
                    solana_sbpf::ebpf::CALL_REG => Flow::Call { syscall: None },
                    solana_sbpf::ebpf::EXIT => Flow::Exit,
                    _ => Flow::Plain,
                };
                DecodedInsn {
                    width,
                    text: text_line,
                    flow,
                }
            },
        ))
    }

    fn from_text_fallback(elf_data: &[u8]) -> Self {
        use object::{Object, ObjectSection};
        let text = object::File::parse(elf_data)
            .ok()
            .and_then(|obj| {
                obj.section_by_name(".text")
                    .and_then(|s| s.data().ok().map(|d| d.to_vec()))
            })
            .unwrap_or_default();
        Self::build(
            &text,
            BTreeMap::new(),
            "unknown".into(),
            |text, ptr, _slots| {
                let start = ptr * solana_sbpf::ebpf::INSN_SIZE;
                let end = (start + solana_sbpf::ebpf::INSN_SIZE).min(text.len());
                let bytes = text
                    .get(start..end)
                    .unwrap_or(&[])
                    .iter()
                    .map(|b| format!("{b:02x}"))
                    .collect::<Vec<_>>()
                    .join(" ");
                DecodedInsn {
                    width: 1,
                    text: bytes,
                    flow: Flow::Plain,
                }
            },
        )
    }

    fn build(
        text: &[u8],
        functions: BTreeMap<usize, String>,
        sbpf_version: String,
        mut decode: impl FnMut(&[u8], usize, usize) -> DecodedInsn,
    ) -> Self {
        let slots = text.len() / solana_sbpf::ebpf::INSN_SIZE;
        let mut lines = Vec::with_capacity(slots + functions.len() + 1);
        let mut pc_line = vec![0u32; slots + 1];
        let mut flow = HashMap::new();

        let mut ptr = 0usize;
        while ptr < slots {
            let decoded = decode(text, ptr, slots);
            if let Some(name) = functions.get(&ptr) {
                lines.push(format!("{name}:"));
            }
            lines.push(format!("{ptr:>7}  {}", decoded.text));
            let line_no = lines.len() as u32;
            for slot in ptr..ptr + decoded.width {
                pc_line[slot] = line_no;
            }
            if decoded.flow != Flow::Plain {
                flow.insert(ptr, decoded.flow);
            }
            ptr += decoded.width;
        }

        Self {
            lines,
            pc_line,
            flow,
            functions,
            sbpf_version,
        }
    }

    pub fn line_of(&self, pc: usize) -> u32 {
        self.pc_line
            .get(pc)
            .copied()
            .filter(|l| *l > 0)
            .unwrap_or(1)
    }

    pub fn flow_of(&self, pc: usize) -> &Flow {
        self.flow.get(&pc).unwrap_or(&Flow::Plain)
    }

    /// The registry's name for the function starting at `pc`, or a name made
    /// from the program counter when the registry has none.
    pub fn function_name(&self, pc: usize) -> String {
        self.functions
            .get(&pc)
            .cloned()
            .unwrap_or_else(|| format!("function_{pc}"))
    }

    pub fn text(&self) -> String {
        let mut s = self.lines.join("\n");
        s.push('\n');
        s
    }
}
