//! Transfer cancellation/progress stays independent of the serial engine lock.
use crate::workspace::Result;
use std::{
    collections::HashMap,
    io::{Read, Write},
    sync::{
        Arc, LazyLock, Mutex,
        atomic::{AtomicBool, AtomicU64, Ordering},
    },
};
#[derive(Default)]
pub struct Transfer {
    pub done: AtomicU64,
    pub total: AtomicU64,
    cancel: AtomicBool,
}
static NEXT: AtomicU64 = AtomicU64::new(1);
static TRANSFERS: LazyLock<Mutex<HashMap<u64, Arc<Transfer>>>> =
    LazyLock::new(|| Mutex::new(HashMap::new()));
impl Transfer {
    pub fn check(&self) -> Result<()> {
        if self.cancel.load(Ordering::Relaxed) {
            Err("Transfer cancelled.".into())
        } else {
            Ok(())
        }
    }
    pub fn copy(&self, source: &mut impl Read, target: &mut impl Write, limit: u64) -> Result<u64> {
        let mut buffer = [0u8; 64 * 1024];
        let mut total = 0u64;
        loop {
            self.check()?;
            let count = source.read(&mut buffer).map_err(|e| e.to_string())?;
            if count == 0 {
                break;
            }
            total = total
                .checked_add(count as u64)
                .ok_or("Transfer is too large.")?;
            if total > limit {
                return Err("Transfer exceeds its size limit.".into());
            }
            target
                .write_all(&buffer[..count])
                .map_err(|e| e.to_string())?;
            self.done.fetch_add(count as u64, Ordering::Relaxed);
        }
        Ok(total)
    }
}
pub fn get(token: u64) -> Result<Arc<Transfer>> {
    if token == 0 {
        return Ok(Arc::default());
    }
    TRANSFERS
        .lock()
        .map_err(|_| "Transfer registry unavailable.")?
        .get(&token)
        .cloned()
        .ok_or("Transfer expired.".into())
}
#[unsafe(no_mangle)]
pub extern "C" fn sv_transfer_new() -> u64 {
    let Ok(mut map) = TRANSFERS.lock() else {
        return 0;
    };
    if map.len() >= 64 {
        return 0;
    }
    let token = NEXT.fetch_add(1, Ordering::Relaxed);
    if token == 0 {
        return 0;
    }
    map.insert(token, Arc::default());
    token
}
#[unsafe(no_mangle)]
pub extern "C" fn sv_transfer_cancel(token: u64) {
    if let Ok(t) = get(token) {
        t.cancel.store(true, Ordering::Relaxed);
    }
}
#[unsafe(no_mangle)]
pub extern "C" fn sv_transfer_done(token: u64) -> u64 {
    get(token)
        .map(|t| t.done.load(Ordering::Relaxed))
        .unwrap_or(0)
}
#[unsafe(no_mangle)]
pub extern "C" fn sv_transfer_total(token: u64) -> u64 {
    get(token)
        .map(|t| t.total.load(Ordering::Relaxed))
        .unwrap_or(0)
}
#[unsafe(no_mangle)]
pub extern "C" fn sv_transfer_update(token: u64, done: u64, total: u64) -> u32 {
    let Ok(t) = get(token) else {
        return 1;
    };
    t.done.store(done, Ordering::Relaxed);
    t.total.store(total, Ordering::Relaxed);
    u32::from(t.cancel.load(Ordering::Relaxed))
}
#[unsafe(no_mangle)]
pub extern "C" fn sv_transfer_release(token: u64) {
    if let Ok(mut m) = TRANSFERS.lock() {
        m.remove(&token);
    }
}
