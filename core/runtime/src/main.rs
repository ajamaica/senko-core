#![forbid(unsafe_code)]
use senko_runtime::{Limits, Machine, NetworkPolicy, Rootfs, RunState};
use std::io::{Read, Write};
use std::sync::atomic::AtomicBool;

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let result = (|| -> Result<u8, Box<dyn std::error::Error>> {
        let mut limits = Limits::default();
        let mut network = NetworkPolicy::Disabled;
        let mut stream = false;
        let mut terminal = false;
        let mut stats = false;
        let mut storage = None;
        let mut environment =
            vec!["PATH=/usr/local/sbin:/usr/local/bin:/usr/sbin:/usr/bin:/sbin:/bin".to_owned(), "HOME=/root".into(), "LANG=C".into()];
        let mut rootfs_bytes = 64 * 1024 * 1024;
        let mut at = 0;
        while args.get(at).is_some_and(|s| {
            matches!(
                s.as_str(),
                "--memory-mib"
                    | "--output-mib"
                    | "--rootfs-mib"
                    | "--instructions"
                    | "--network"
                    | "--stream"
                    | "--tty"
                    | "--stats"
                    | "--env"
                    | "--storage"
            )
        }) {
            let option = &args[at];
            if option == "--stats" {
                stats = true;
                at += 1;
                continue;
            }
            if option == "--stream" || option == "--tty" {
                terminal |= option == "--tty";
                stream = true;
                at += 1;
                continue;
            }
            if option == "--storage" {
                storage = Some(args.get(at + 1).ok_or("missing storage directory")?.clone());
                at += 2;
                continue;
            }
            if option == "--env" {
                let value = args.get(at + 1).ok_or("missing environment value")?;
                let (name, _) = value.split_once('=').filter(|(name, _)| !name.is_empty()).ok_or("environment must be NAME=value")?;
                environment.retain(|v| v.split_once('=').is_none_or(|(key, _)| key != name));
                environment.push(value.clone());
                at += 2;
                continue;
            }
            if option == "--network" {
                network = match args.get(at + 1).map(String::as_str) {
                    Some("disabled") => NetworkPolicy::Disabled,
                    Some("loopback") => NetworkPolicy::Loopback,
                    Some("host") => NetworkPolicy::Host,
                    _ => return Err("network must be disabled, loopback or host".into()),
                };
                at += 2;
                continue;
            }
            let value: u64 = args.get(at + 1).ok_or("missing limit value")?.parse()?;
            if value == 0 {
                return Err("limits must be positive".into());
            }
            match option.as_str() {
                "--instructions" => limits.instructions = value,
                "--output-mib" => limits.output_bytes = usize::try_from(value)?.checked_mul(1024 * 1024).ok_or("limit overflow")?,
                "--memory-mib" => limits.memory_bytes = usize::try_from(value)?.checked_mul(1024 * 1024).ok_or("limit overflow")?,
                _ => rootfs_bytes = usize::try_from(value)?.checked_mul(1024 * 1024).ok_or("limit overflow")?,
            }
            at += 2;
        }
        let configured_instructions = args[..at].iter().any(|s| s == "--instructions");
        let args = &args[at..];
        let mut machine = if args.first().is_some_and(|s| s == "--rootfs") && args.len() >= 3 {
            let source = std::path::Path::new(&args[1]);
            let rootfs = match storage {
                Some(ref path) => Rootfs::persistent(source, std::path::Path::new(path), rootfs_bytes)?,
                None => Rootfs::import(source, rootfs_bytes)?,
            };
            let mut random = [0u8; 16];
            std::fs::File::open("/dev/urandom")?.read_exact(&mut random)?;
            Machine::from_rootfs(
                rootfs,
                &args[2],
                &args[2..],
                &environment,
                random,
                Limits { instructions: if configured_instructions { limits.instructions } else { 10_000_000 }, ..limits },
            )?
        } else if args.len() == 1 && storage.is_none() {
            let mut bytes = Vec::new();
            std::fs::File::open(&args[0])?.take(128 * 1024 * 1024 + 1).read_to_end(&mut bytes)?;
            Machine::load(&bytes, limits)?
        } else {
            return Err("usage: senko-run [--storage DIRECTORY] [--stream|--tty] [--network disabled|loopback|host] [--env NAME=value] [--memory-mib N] [--rootfs-mib N] [--output-mib N] [--instructions N] [--stats] STATIC_AARCH64_ELF | --rootfs DIRECTORY PROGRAM [ARGS...]".into());
        };
        machine.set_network_policy(network)?;
        let _host_terminal = if terminal { HostTerminal::attach(&mut machine)? } else { None };
        if terminal && _host_terminal.is_none() {
            machine.enable_terminal(80, 24)?;
        }
        let result = if stream { run_stream(&mut machine) } else { machine.run(&AtomicBool::new(false)) };
        let checkpoint = machine.checkpoint();
        std::io::stdout().write_all(machine.stdout())?;
        std::io::stderr().write_all(machine.stderr())?;
        checkpoint?;
        let exit = result?;
        if stats {
            // One line a benchmark harness can parse: guest instructions interpreted.
            eprintln!("senko-run: instructions={}", exit.instructions);
        }
        if exit.unsupported_syscalls != 0 {
            eprintln!("senko-run: {} unimplemented syscall(s) returned ENOSYS", exit.unsupported_syscalls);
        }
        Ok(exit.code)
    })();
    match result {
        Ok(code) => std::process::exit(i32::from(code)),
        Err(error) => {
            eprintln!("senko-run: {error}");
            std::process::exit(125);
        }
    }
}

fn run_stream(machine: &mut Machine) -> Result<senko_runtime::Exit, senko_runtime::Error> {
    let (tx, rx) = std::sync::mpsc::sync_channel(4);
    machine.open_stdin();
    std::thread::spawn(move || {
        let mut input = std::io::stdin().lock();
        loop {
            let mut chunk = vec![0; 4096];
            match input.read(&mut chunk) {
                Ok(0) => break,
                Ok(n) => {
                    chunk.truncate(n);
                    if tx.send(Ok(chunk)).is_err() {
                        break;
                    }
                }
                Err(e) => {
                    let _ = tx.send(Err(e.to_string()));
                    break;
                }
            }
        }
    });
    let cancelled = AtomicBool::new(false);
    let mut pending = Vec::new();
    loop {
        if pending.is_empty() {
            match rx.try_recv() {
                Ok(Ok(bytes)) => pending = bytes,
                Ok(Err(e)) => return Err(senko_runtime::Error::Io(e)),
                Err(std::sync::mpsc::TryRecvError::Disconnected) => machine.close_stdin(),
                Err(std::sync::mpsc::TryRecvError::Empty) => {}
            }
        }
        if !pending.is_empty() {
            let accepted = machine.write_stdin(&pending)?;
            pending.drain(..accepted);
        }
        let state = machine.run_slice(&cancelled, 10_000);
        let mut stdout = std::io::stdout().lock();
        let mut stderr = std::io::stderr().lock();
        stdout.write_all(&machine.take_stdout()).and_then(|_| stdout.flush()).map_err(|e| senko_runtime::Error::Io(e.to_string()))?;
        stderr.write_all(&machine.take_stderr()).and_then(|_| stderr.flush()).map_err(|e| senko_runtime::Error::Io(e.to_string()))?;
        match state? {
            RunState::Exited(exit) => return Ok(exit),
            RunState::Waiting => std::thread::sleep(std::time::Duration::from_millis(1)),
            RunState::Ready => {}
        }
    }
}

struct HostTerminal(rustix::termios::Termios);
impl HostTerminal {
    fn attach(machine: &mut Machine) -> Result<Option<Self>, Box<dyn std::error::Error>> {
        let stdin = std::io::stdin();
        if !rustix::termios::isatty(&stdin) {
            return Ok(None);
        }
        let saved = rustix::termios::tcgetattr(&stdin)?;
        let size = rustix::termios::tcgetwinsize(&stdin)?;
        machine.enable_terminal(if size.ws_col == 0 { 80 } else { size.ws_col }, if size.ws_row == 0 { 24 } else { size.ws_row })?;
        let mut raw = saved.clone();
        raw.make_raw();
        rustix::termios::tcsetattr(&stdin, rustix::termios::OptionalActions::Now, &raw)?;
        Ok(Some(Self(saved)))
    }
}
impl Drop for HostTerminal {
    fn drop(&mut self) {
        loop {
            match rustix::termios::tcsetattr(std::io::stdin(), rustix::termios::OptionalActions::Now, &self.0) {
                Ok(()) => break,
                Err(rustix::io::Errno::INTR) => continue,
                Err(error) => {
                    eprintln!("senko-run: could not restore host terminal: {error}");
                    break;
                }
            }
        }
    }
}
