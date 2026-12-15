use senko_runtime::{Access, Error, Limits, Machine};
use std::sync::atomic::AtomicBool;

// Small independent ELF fixture builder. End-to-end tests also use LLVM-assembled ELF files.
fn elf(words: &[u32]) -> Vec<u8> {
    let mut bytes = vec![0; 128];
    bytes[..7].copy_from_slice(b"\x7fELF\x02\x01\x01");
    bytes[16..18].copy_from_slice(&2_u16.to_le_bytes());
    bytes[18..20].copy_from_slice(&183_u16.to_le_bytes());
    bytes[20..24].copy_from_slice(&1_u32.to_le_bytes());
    bytes[24..32].copy_from_slice(&0x1000_u64.to_le_bytes());
    bytes[32..40].copy_from_slice(&64_u64.to_le_bytes());
    bytes[52..54].copy_from_slice(&64_u16.to_le_bytes());
    bytes[54..56].copy_from_slice(&56_u16.to_le_bytes());
    bytes[56..58].copy_from_slice(&1_u16.to_le_bytes());
    bytes[64..68].copy_from_slice(&1_u32.to_le_bytes());
    bytes[68..72].copy_from_slice(&5_u32.to_le_bytes());
    bytes[72..80].copy_from_slice(&128_u64.to_le_bytes());
    bytes[80..88].copy_from_slice(&0x1000_u64.to_le_bytes());
    let size = (words.len() * 4) as u64;
    bytes[96..104].copy_from_slice(&size.to_le_bytes());
    bytes[104..112].copy_from_slice(&size.to_le_bytes());
    bytes[112..120].copy_from_slice(&1_u64.to_le_bytes());
    bytes.extend(words.iter().flat_map(|word| word.to_le_bytes()));
    bytes
}

fn run(bytes: &[u8]) -> Result<senko_runtime::Exit, Error> {
    Machine::load(bytes, Limits::default())?.run(&AtomicBool::new(false))
}
const EXIT_42: [u32; 3] = [0xd2800540, 0xd2800ba8, 0xd4000001];

#[test]
fn real_linux_exit_abi_and_repeat_run() {
    let mut machine = Machine::load(&elf(&EXIT_42), Limits::default()).unwrap();
    let exit = machine.run(&AtomicBool::new(false)).unwrap();
    assert_eq!(exit.code, 42);
    assert_eq!(exit.instructions, 3);
    assert_eq!(machine.run(&AtomicBool::new(false)), Ok(exit));
}

#[test]
fn every_truncated_prefix_is_rejected() {
    let input = elf(&EXIT_42);
    for end in 0..input.len() {
        assert!(Machine::load(&input[..end], Limits::default()).is_err(), "prefix {end}");
    }
}

#[test]
fn incompatible_elf_types_and_architectures_are_explicit() {
    for (offset, value) in [(4, 1), (5, 2), (7, 9), (16, 3), (18, 62), (64, 3), (64, 2), (64, 7)] {
        let mut input = elf(&EXIT_42);
        input[offset] = value;
        assert!(matches!(Machine::load(&input, Limits::default()), Err(Error::UnsupportedElf(_))));
    }
}

#[test]
fn hostile_ranges_and_memory_sizes_are_rejected() {
    for offset in [24, 32, 72, 80, 96, 104, 112] {
        let mut input = elf(&EXIT_42);
        input[offset..offset + 8].copy_from_slice(&u64::MAX.to_le_bytes());
        assert!(Machine::load(&input, Limits::default()).is_err(), "offset {offset}");
    }
    let mut input = elf(&EXIT_42);
    input[104..112].copy_from_slice(&(128_u64 * 1024 * 1024).to_le_bytes());
    assert!(matches!(Machine::load(&input, Limits::default()), Err(Error::Limit("memory budget"))));
}

#[test]
fn entry_must_be_aligned_and_executable() {
    let mut input = elf(&EXIT_42);
    input[68] = 4;
    assert!(matches!(run(&input), Err(Error::MemoryFault { access: Access::Execute, .. })));
    input[68] = 5;
    input[24] = 1;
    assert!(matches!(run(&input), Err(Error::InvalidElf("unaligned entry point"))));
}

#[test]
fn cancellation_and_instruction_budget_bound_infinite_loops() {
    let input = elf(&[0x14000000]); // b .
    let limits = Limits { instructions: 32, ..Limits::default() };
    let mut machine = Machine::load(&input, limits).unwrap();
    assert_eq!(machine.run(&AtomicBool::new(true)), Err(Error::Cancelled));
    assert_eq!(machine.run(&AtomicBool::new(false)), Err(Error::Limit("instruction budget")));
}

#[test]
fn unknown_syscall_returns_enosys() {
    // mov x8, #9000; svc #0; mov x8, #93; svc #0
    let exit = run(&elf(&[0xd2846508, 0xd4000001, 0xd2800ba8, 0xd4000001])).unwrap();
    assert_eq!(exit.code, (-38_i32) as u8);
    assert_eq!(exit.unsupported_syscalls, 1);
}

#[test]
fn write_bad_pointer_returns_efault_instead_of_host_access() {
    // write(1, NULL, 1), then exit using the syscall return value.
    let exit = run(&elf(&[0xd2800020, 0xd2800001, 0xd2800022, 0xd2800808, 0xd4000001, 0xd2800ba8, 0xd4000001])).unwrap();
    assert_eq!(exit.code, (-14_i32) as u8);
}

#[test]
fn write_cannot_exceed_output_budget() {
    let input = elf(&[0xd2800020, 0xd2800001, 0xd2800022, 0xd2800808, 0xd4000001]);
    let limits = Limits { output_bytes: 0, ..Limits::default() };
    let mut machine = Machine::load(&input, limits).unwrap();
    assert_eq!(machine.run(&AtomicBool::new(false)), Err(Error::Limit("output budget")));
    assert!(machine.stdout().is_empty());
}

#[test]
fn guest_store_cannot_modify_read_only_code() {
    let input = elf(&[0x10000001, 0xf9000020]); // adr x1, .; str x0, [x1]
    assert!(matches!(run(&input), Err(Error::MemoryFault { access: Access::Write, .. })));
}

#[test]
fn unsupported_instruction_reports_exact_pc_and_word() {
    assert_eq!(run(&elf(&[0])), Err(Error::UnsupportedInstruction { pc: 0x1000, instruction: 0 }));
}

#[test]
fn bounded_header_mutations_never_panic() {
    let original = elf(&EXIT_42);
    for offset in 0..128 {
        for value in [0, 0x80, 0xff] {
            let mut input = original.clone();
            input[offset] = value;
            let _ = Machine::load(&input, Limits { memory_bytes: 128 * 1024, ..Limits::default() });
        }
    }
}

#[test]
fn host_budget_renewal_preserves_cumulative_progress_and_cancellation() {
    let mut machine = Machine::load(&elf(&EXIT_42), Limits { instructions: 2, ..Limits::default() }).unwrap();
    assert_eq!(machine.run_slice(&AtomicBool::new(false), 2), Ok(senko_runtime::RunState::Ready));
    machine.renew_budget();
    let exit = machine.run(&AtomicBool::new(false)).unwrap();
    assert_eq!((exit.code, exit.instructions), (42, 3));
    let mut machine = Machine::load(&elf(&[0x14000000]), Limits { instructions: 4, ..Limits::default() }).unwrap();
    for _ in 0..20 {
        machine.renew_budget();
        assert_eq!(machine.run_slice(&AtomicBool::new(false), 4), Ok(senko_runtime::RunState::Ready));
    }
    machine.renew_budget();
    assert_eq!(machine.run(&AtomicBool::new(true)), Err(Error::Cancelled));
}

#[test]
fn renewal_requires_consuming_output_to_release_its_capacity() {
    // write(1, 0x1000, 1), then repeat the svc (write returns 1 in x0).
    let program = elf(&[0xd2800020, 0xd2820001, 0xd2800022, 0xd2800808, 0xd4000001, 0x17ffffff]);
    let limits = Limits { output_bytes: 1, instructions: 64, ..Limits::default() };
    for drain in [false, true] {
        let mut machine = Machine::load(&program, limits).unwrap();
        machine.run_slice(&AtomicBool::new(false), 5).unwrap();
        assert_eq!(machine.stdout().len(), 1);
        if drain {
            machine.take_stdout();
        } else {
            machine.renew_budget();
        }
        assert_eq!(machine.run_slice(&AtomicBool::new(false), 2), Err(Error::Limit("output budget")));
    }
    let mut machine = Machine::load(&program, limits).unwrap();
    for cycle in 0..50 {
        machine.run_slice(&AtomicBool::new(false), if cycle == 0 { 5 } else { 2 }).unwrap();
        assert_eq!(machine.take_stdout(), vec![0x20]);
        machine.renew_budget();
    }
}
