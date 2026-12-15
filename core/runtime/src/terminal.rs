//! One guest controlling terminal per machine. Host UI owns its master transport.
use crate::{Error, Input};
use std::collections::VecDeque;
#[derive(Clone)]
pub(crate) struct Terminal {
    pub settings: [u8; 36],
    pub size: [u8; 8],
    pub foreground: u64,
    pub session: u64,
    pub records: VecDeque<usize>,
    line: Vec<u8>,
}
impl Terminal {
    pub fn new(columns: u16, rows: u16) -> Self {
        let mut settings = [0; 36];
        settings[0..4].copy_from_slice(&0x100u32.to_le_bytes()); // ICRNL; no software flow control.
        settings[4..8].copy_from_slice(&5u32.to_le_bytes()); // OPOST|ONLCR.
        settings[8..12].copy_from_slice(&0xbfu32.to_le_bytes()); // CS8|CREAD|B38400.
        settings[12..16].copy_from_slice(&0x8a3bu32.to_le_bytes());
        settings[17..36].copy_from_slice(&[3, 28, 127, 21, 4, 0, 1, 0, 17, 19, 26, 0, 18, 15, 23, 22, 0, 0, 0]);
        let mut size = [0; 8];
        size[..2].copy_from_slice(&rows.to_le_bytes());
        size[2..4].copy_from_slice(&columns.to_le_bytes());
        Self { settings, size, foreground: 1, session: 1, records: VecDeque::new(), line: Vec::new() }
    }
    pub fn flags(&self, offset: usize) -> u32 {
        u32::from_le_bytes(self.settings[offset..offset + 4].try_into().unwrap())
    }
    pub fn canonical(&self) -> bool {
        self.flags(12) & 2 != 0
    }
    pub fn output(&self, bytes: &[u8]) -> Vec<u8> {
        if self.flags(4) & 5 != 5 {
            return bytes.to_vec();
        }
        let mut out = Vec::with_capacity(bytes.len());
        for byte in bytes {
            if *byte == b'\n' {
                out.push(b'\r');
            }
            out.push(*byte);
        }
        out
    }
}
impl Input {
    pub fn close(&mut self) {
        self.open = false;
        if let Some(t) = &mut self.terminal
            && !t.line.is_empty()
        {
            t.records.push_back(t.line.len());
            self.data.extend(t.line.drain(..));
        }
    }
    pub fn terminal_settings(&mut self, settings: [u8; 36], flush: bool) -> Result<(), i64> {
        let t = self.terminal.as_mut().ok_or(-25)?;
        let iflag = u32::from_le_bytes(settings[0..4].try_into().unwrap());
        let oflag = u32::from_le_bytes(settings[4..8].try_into().unwrap());
        let lflag = u32::from_le_bytes(settings[12..16].try_into().unwrap());
        // Timed/nontrivial VMIN reads and software flow control need separate support.
        if iflag & 0x1400 != 0 || oflag & !5 != 0 || lflag & 2 == 0 && (settings[22] != 0 || settings[23] > 1) {
            return Err(-95);
        }
        if flush {
            self.data.clear();
            t.line.clear();
            t.records.clear();
        }
        if t.canonical() && lflag & 2 == 0 {
            self.data.extend(t.line.drain(..));
            t.records.clear();
        } else if !t.canonical() && lflag & 2 != 0 && !self.data.is_empty() {
            t.records.push_back(self.data.len());
        }
        t.settings = settings;
        Ok(())
    }
    pub fn readable(&self) -> bool {
        !self.data.is_empty() || !self.open || self.terminal.as_ref().is_some_and(|t| t.records.front() == Some(&0))
    }
    pub fn feed(&mut self, bytes: &[u8]) -> (usize, Vec<u8>, Vec<u64>) {
        let Some(t) = &mut self.terminal else {
            let count = bytes.len().min(65536 - self.data.len());
            self.data.extend(&bytes[..count]);
            return (count, Vec::new(), Vec::new());
        };
        let iflag = t.flags(0);
        let lflag = t.flags(12);
        let canonical = t.canonical();
        let echo = lflag & 8 != 0;
        let mut output = Vec::new();
        let mut signals = Vec::new();
        let mut count = 0;
        for &original in bytes {
            let mut byte = original;
            if self.data.len() + t.line.len() + t.records.len() >= 65536 {
                break;
            }
            count += 1;
            if iflag & 0x20 != 0 {
                byte &= 127;
            }
            if byte == b'\r' {
                if iflag & 0x80 != 0 {
                    continue;
                }
                if iflag & 0x100 != 0 {
                    byte = b'\n';
                }
            } else if byte == b'\n' && iflag & 0x40 != 0 {
                byte = b'\r';
            }
            if lflag & 1 != 0 && byte != 0 {
                let signal = if byte == t.settings[17] {
                    2
                } else if byte == t.settings[18] {
                    3
                } else if byte == t.settings[27] {
                    20
                } else {
                    0
                };
                if signal != 0 {
                    signals.push(signal);
                    if lflag & 0x80 == 0 {
                        self.data.clear();
                        t.line.clear();
                        t.records.clear();
                    }
                    if echo {
                        output.extend_from_slice(&[b'^', byte ^ 64, b'\n']);
                    }
                    continue;
                }
            }
            if canonical && byte != 0 {
                if byte == t.settings[19] {
                    // VERASE
                    if t.line.pop().is_some() && echo {
                        output.extend_from_slice(b"\x08 \x08");
                    }
                    continue;
                }
                if byte == t.settings[20] {
                    // VKILL
                    t.line.clear();
                    if echo {
                        output.extend_from_slice(b"^U\n");
                    }
                    continue;
                }
                if byte == t.settings[21] {
                    // VEOF is a record boundary, not terminal closure.
                    t.records.push_back(t.line.len());
                    self.data.extend(t.line.drain(..));
                    continue;
                }
            }
            if echo {
                output.push(byte);
            }
            if canonical {
                t.line.push(byte);
                if byte == b'\n' || byte != 0 && (byte == t.settings[28] || byte == t.settings[33]) {
                    t.records.push_back(t.line.len());
                    self.data.extend(t.line.drain(..));
                }
            } else {
                self.data.push_back(byte);
            }
        }
        (count, t.output(&output), signals)
    }
    pub fn read_size(&mut self, count: usize) -> Option<usize> {
        if let Some(t) = &mut self.terminal {
            if t.canonical() {
                if let Some(record) = t.records.front() {
                    return Some(count.min(*record));
                }
            } else if t.settings[23] == 0 {
                return Some(count.min(self.data.len()));
            }
        }
        if self.data.is_empty() && self.open { None } else { Some(count.min(self.data.len())) }
    }
    pub fn consume(&mut self, count: usize) -> Vec<u8> {
        if let Some(t) = &mut self.terminal
            && t.canonical()
            && let Some(record) = t.records.front_mut()
        {
            *record -= count;
            if *record == 0 {
                t.records.pop_front();
            }
        }
        self.data.drain(..count).collect()
    }
}
impl crate::Machine {
    /// Attach one controlling terminal before the guest starts. All three stdio FDs share it.
    pub fn enable_terminal(&mut self, columns: u16, rows: u16) -> Result<(), Error> {
        if self.steps != 0 || self.linux.is_none() {
            return Err(Error::UnsupportedElf("terminal must be attached before rootfs execution"));
        }
        self.input.borrow_mut().terminal = Some(Terminal::new(columns, rows));
        self.input.borrow_mut().open = true;
        self.attach_terminal();
        Ok(())
    }
    pub fn resize_terminal(&mut self, columns: u16, rows: u16) -> Result<(), Error> {
        let group = {
            let mut input = self.input.borrow_mut();
            let t = input.terminal.as_mut().ok_or(Error::UnsupportedElf("no terminal attached"))?;
            t.size[..2].copy_from_slice(&rows.to_le_bytes());
            t.size[2..4].copy_from_slice(&columns.to_le_bytes());
            t.foreground
        };
        self.terminal_signal(group, 28);
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    fn input() -> Input {
        Input { open: true, terminal: Some(Terminal::new(80, 24)), ..Default::default() }
    }
    #[test]
    fn canonical_records_erase_eof_and_hangup_are_distinct() {
        let mut i = input();
        let (n, echo, signals) = i.feed(b"ab\x7fc");
        assert_eq!(n, 4);
        assert!(signals.is_empty());
        assert_eq!(echo, b"ab\x08 \x08c");
        assert!(!i.readable());
        assert_eq!(i.read_size(20), None);
        i.feed(b"\x04\x04next\n");
        assert_eq!(i.read_size(20), Some(2));
        assert_eq!(i.consume(2), b"ac");
        assert_eq!(i.read_size(20), Some(0));
        assert_eq!(i.consume(0), b"");
        assert!(i.open);
        assert_eq!(i.read_size(20), Some(5));
        assert_eq!(i.consume(5), b"next\n");
        i.feed(b"partial");
        i.close();
        assert_eq!(i.read_size(20), Some(7));
        assert_eq!(i.consume(7), b"partial");
        assert_eq!(i.read_size(20), Some(0));
    }
    #[test]
    fn raw_mode_and_signal_characters_preserve_bounds() {
        let mut i = input();
        i.feed(b"pending");
        let (_, echo, signals) = i.feed(b"\x03");
        assert_eq!(signals, vec![2]);
        assert_eq!(echo, b"^C\r\n");
        assert_eq!(i.read_size(10), None);
        let mut settings = i.terminal.as_ref().unwrap().settings;
        settings[12..16].copy_from_slice(&0u32.to_le_bytes());
        i.terminal_settings(settings, false).unwrap();
        let (_, echo, signals) = i.feed(b"\x03");
        assert!(echo.is_empty() && signals.is_empty());
        assert_eq!(i.consume(1), b"\x03");
        let (count, _, _) = i.feed(&vec![42; 70000]);
        assert_eq!(count, 65536);
        assert_eq!(i.feed(b"x").0, 0);
        assert_eq!(i.read_size(9), Some(9));
        i.consume(9);
        assert_eq!(i.feed(b"1234567890").0, 9);
        settings[22] = 1;
        assert_eq!(i.terminal_settings(settings, true), Err(-95));
        assert_eq!(i.data.len(), 65536);
    }
}
