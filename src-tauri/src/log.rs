use std::{
    collections::VecDeque,
    sync::{Arc, Mutex, OnceLock},
    time::{SystemTime, UNIX_EPOCH},
};

use serde::Serialize;
use tauri::{AppHandle, Emitter};

const CAP: usize = 600;

#[derive(Serialize, Clone)]
pub struct LogLine {
    pub ts: u64,
    pub level: &'static str,
    pub msg: String,
}

struct Inner {
    buf: Mutex<VecDeque<LogLine>>,
    app: OnceLock<AppHandle>,
}

/// Ring-buffered log that also streams each line to the UI as a `log` event.
#[derive(Clone)]
pub struct Log(Option<Arc<Inner>>);

impl Log {
    pub fn new() -> Self {
        Log(Some(Arc::new(Inner { buf: Mutex::new(VecDeque::with_capacity(CAP)), app: OnceLock::new() })))
    }

    /// A log that discards everything (used by probe proxies).
    pub fn null() -> Self {
        Log(None)
    }

    pub fn attach(&self, app: AppHandle) {
        if let Some(i) = &self.0 {
            let _ = i.app.set(app);
        }
    }

    fn push(&self, level: &'static str, msg: impl Into<String>) {
        let Some(i) = &self.0 else { return };
        let line = LogLine { ts: now_ms(), level, msg: msg.into() };
        {
            let mut b = i.buf.lock().unwrap();
            if b.len() >= CAP {
                b.pop_front();
            }
            b.push_back(line.clone());
        }
        if let Some(app) = i.app.get() {
            let _ = app.emit("log", &line);
        }
    }

    pub fn info(&self, m: impl Into<String>) {
        self.push("info", m)
    }
    pub fn ok(&self, m: impl Into<String>) {
        self.push("ok", m)
    }
    pub fn warn(&self, m: impl Into<String>) {
        self.push("warn", m)
    }
    pub fn error(&self, m: impl Into<String>) {
        self.push("error", m)
    }

    pub fn recent(&self) -> Vec<LogLine> {
        self.0.as_ref().map(|i| i.buf.lock().unwrap().iter().cloned().collect()).unwrap_or_default()
    }
}

pub fn now_ms() -> u64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map(|d| d.as_millis() as u64).unwrap_or(0)
}
