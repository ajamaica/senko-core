//! The /proc files tools read to size themselves or report on the system. Each is an ordinary
//! read-only file in the guest's /proc whose contents are written when it is opened, so stat, access
//! and directory listings need nothing special. The rest of /proc does not exist.
use super::{Linux, monotonic};
use crate::{Machine, fs::Rootfs};
use std::fmt::Write;

const FILES: [&str; 8] =
    ["/proc/cpuinfo", "/proc/loadavg", "/proc/meminfo", "/proc/mounts", "/proc/stat", "/proc/uptime", "/proc/version", "/proc/self/mounts"];

impl Machine {
    pub(crate) fn register_proc_files(&mut self) {
        let Some(linux) = &self.linux else {
            return;
        };
        let mut fs = linux.fs.borrow_mut();
        // /proc/self is an ordinary directory and is saved like one.
        if fs.lookup("/", "/proc", false).is_ok() && fs.lookup("/", "/proc/self", false).is_err() {
            let _ = fs.mkdir("/", "/proc/self", 0o555);
        }
        fs.add_generated(&FILES);
    }
    /// What `name`, one of `FILES`, says now. Sizes and times agree with sysinfo and getrusage.
    pub(super) fn proc_file(&self, l: &Linux, fs: &Rootfs, name: &str) -> String {
        let mut text = String::new();
        let up = monotonic();
        // Hundredths of a second of guest work, at the nominal 100 MIPS getrusage uses.
        let busy = self.steps / 1_000_000;
        let elapsed = (up.as_millis() / 10) as u64;
        let tasks = self.children.len() + 1;
        let _ = match name {
            "/proc/meminfo" => {
                let total = self.limits.memory_bytes as u64 / 1024;
                let free = total.saturating_sub(self.memory_bytes() as u64 / 1024);
                [
                    ("MemTotal", total),
                    ("MemFree", free),
                    ("MemAvailable", free),
                    ("Buffers", 0),
                    ("Cached", 0),
                    ("SwapTotal", 0),
                    ("SwapFree", 0),
                ]
                .iter()
                .try_for_each(|(label, kib)| writeln!(text, "{:<15}{kib:>9} kB", format!("{label}:")))
            }
            "/proc/cpuinfo" => write!(
                text,
                "processor\t: 0\nBogoMIPS\t: 200.00\nFeatures\t: {}\nCPU implementer\t: 0x00\nCPU architecture: 8\nCPU variant\t: 0x0\nCPU part\t: 0x000\nCPU revision\t: 0\n\n",
                crate::elf::features()
            ),
            "/proc/stat" => {
                let started = crate::fs::now()[0].saturating_sub(up.as_secs());
                let idle = elapsed.saturating_sub(busy);
                write!(
                    text,
                    "cpu  {busy} 0 0 {idle} 0 0 0 0 0 0\ncpu0 {busy} 0 0 {idle} 0 0 0 0 0 0\nintr 0\nctxt 0\nbtime {started}\nprocesses {}\nprocs_running 1\nprocs_blocked 0\n",
                    self.next_pid - 1
                )
            }
            "/proc/uptime" => {
                let idle = elapsed.saturating_sub(busy);
                writeln!(text, "{}.{:02} {}.{:02}", elapsed / 100, elapsed % 100, idle / 100, idle % 100)
            }
            "/proc/loadavg" => writeln!(text, "0.00 0.00 0.00 1/{tasks} {}", l.pid),
            "/proc/version" => writeln!(text, "Linux version 6.1.0 (senko) Senko Rust runtime"),
            _ => {
                text.push_str("senko / senko rw,relatime 0 0\n");
                fs.mounted().iter().try_for_each(|(target, read_only)| {
                    // Fields are separated by spaces, so those in a path are written in octal.
                    let target = target.replace('\\', "\\134").replace(' ', "\\040").replace('\t', "\\011").replace('\n', "\\012");
                    writeln!(text, "senko {target} senko {},relatime 0 0", if *read_only { "ro" } else { "rw" })
                })
            }
        };
        text
    }
}
