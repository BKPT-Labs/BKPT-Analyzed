// SPDX-License-Identifier: GPL-3.0-or-later
//! Log sidebar model, mirroring `Panels/LogPanel.h`: two tabs (System / User),
//! 50 000 lines each, thread-safe pending queues drained at 15 Hz by the UI.
//! System lines: `[h:mm:ss pm] [LEVEL]  message`. User lines (firmware string
//! messages): `[  12.345678] message`.

use std::collections::VecDeque;
use std::sync::{Mutex, OnceLock};

pub const MAX_LINES: usize = 50_000;
pub const MAX_PENDING: usize = 500;

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Level {
    Info,
    Warning,
    Error,
    State,
    Data,
}

impl Level {
    fn prefix(self) -> &'static str {
        match self {
            Level::Info => "[INFO]  ",
            Level::Warning => "[WARN]  ",
            Level::Error => "[ERROR] ",
            Level::State => "[STATE] ",
            Level::Data => "[DATA]  ",
        }
    }
}

#[derive(Clone, Debug)]
pub struct Line {
    pub level: Level,
    pub text: String,
}

struct Pending {
    system: VecDeque<Line>,
    user: VecDeque<Line>,
}

static PENDING: OnceLock<Mutex<Pending>> = OnceLock::new();

fn pending() -> &'static Mutex<Pending> {
    PENDING.get_or_init(|| {
        Mutex::new(Pending {
            system: VecDeque::new(),
            user: VecDeque::new(),
        })
    })
}

/// Wall-clock "3:07:42 pm" like juce::Time::toString(false, true, true, true).
fn clock_stamp() -> String {
    // local time via std only: seconds since midnight, offset from the OS
    let secs = local_seconds_since_midnight();
    let (h, m, s) = (secs / 3600, (secs / 60) % 60, secs % 60);
    let (h12, ampm) = match h {
        0 => (12, "am"),
        1..=11 => (h, "am"),
        12 => (12, "pm"),
        _ => (h - 12, "pm"),
    };
    format!("{h12}:{m:02}:{s:02} {ampm}")
}

#[cfg(windows)]
fn local_seconds_since_midnight() -> u64 {
    #[repr(C)]
    #[derive(Default)]
    struct SystemTime {
        year: u16,
        month: u16,
        dow: u16,
        day: u16,
        hour: u16,
        minute: u16,
        second: u16,
        ms: u16,
    }
    extern "system" {
        fn GetLocalTime(t: *mut SystemTime);
    }
    let mut t = SystemTime::default();
    unsafe { GetLocalTime(&mut t) };
    t.hour as u64 * 3600 + t.minute as u64 * 60 + t.second as u64
}

#[cfg(not(windows))]
fn local_seconds_since_midnight() -> u64 {
    extern "C" {
        fn time(t: *mut i64) -> i64;
        fn localtime_r(t: *const i64, out: *mut Tm) -> *mut Tm;
    }
    #[repr(C)]
    struct Tm {
        sec: i32,
        min: i32,
        hour: i32,
        mday: i32,
        mon: i32,
        year: i32,
        wday: i32,
        yday: i32,
        isdst: i32,
        gmtoff: i64,
        zone: *const i8,
    }
    let mut now = 0i64;
    unsafe { time(&mut now) };
    // SAFETY: Tm is plain-old-data; localtime_r fills every field we read.
    let mut tm: Tm = unsafe { std::mem::zeroed() };
    unsafe { localtime_r(&now, &mut tm) };
    tm.hour as u64 * 3600 + tm.min as u64 * 60 + tm.sec as u64
}

impl Line {
    pub fn system(level: Level, msg: &str) -> Self {
        Self { level, text: format!("[{}] {}{}", clock_stamp(), level.prefix(), msg) }
    }
}

/// System log line (thread-safe; drops beyond MAX_PENDING like the JUCE panel).
pub fn log(level: Level, msg: impl AsRef<str>) {
    let line = Line::system(level, msg.as_ref());
    if let Ok(mut p) = pending().lock() {
        if p.system.len() < MAX_PENDING {
            p.system.push_back(line);
        }
    }
}

/// User (firmware string message) line, trace-relative seconds.
pub fn user_message(time_sec: f64, msg: impl AsRef<str>) {
    let text = format!("[{time_sec:10.6}] {}", msg.as_ref());
    if let Ok(mut p) = pending().lock() {
        if p.user.len() < MAX_PENDING {
            p.user.push_back(Line {
                level: Level::Data,
                text,
            });
        }
    }
}

pub fn info(msg: impl AsRef<str>) {
    log(Level::Info, msg)
}
pub fn warn(msg: impl AsRef<str>) {
    log(Level::Warning, msg)
}
pub fn error(msg: impl AsRef<str>) {
    log(Level::Error, msg)
}
pub fn state(msg: impl AsRef<str>) {
    log(Level::State, msg)
}

/// UI-side store: drained from the pending queues by the app's 15 Hz timer.
#[derive(Default)]
pub struct LogStore {
    first_system: usize,
    first_user: usize,
    pub system: VecDeque<Line>,
    pub user: VecDeque<Line>,
}

impl LogStore {
    /// Move pending lines in. Returns true if anything changed.
    pub fn drain(&mut self) -> bool {
        let Ok(mut p) = pending().lock() else {
            return false;
        };
        let mut changed = false;
        while let Some(line) = p.system.pop_front() {
            self.append(false, line);
            changed = true;
        }
        while let Some(line) = p.user.pop_front() {
            self.append(true, line);
            changed = true;
        }
        changed
    }

    pub fn rows(&self, user: bool) -> (usize, &VecDeque<Line>) {
        if user { (self.first_user, &self.user) } else { (self.first_system, &self.system) }
    }

    pub fn append(&mut self, user: bool, line: Line) {
        let (first, rows) = if user { (&mut self.first_user, &mut self.user) } else { (&mut self.first_system, &mut self.system) };
        if rows.len() >= MAX_LINES {
            *first += 1;
            rows.pop_front();
        }
        rows.push_back(line);
    }

    pub fn clear(&mut self, user_tab: bool) {
        if user_tab {
            self.first_user += self.user.len();
            self.user.clear()
        } else {
            self.first_system += self.system.len();
            self.system.clear()
        }
    }

    pub fn all_text(&self, user_tab: bool) -> String {
        let src = if user_tab { &self.user } else { &self.system };
        let mut s = String::new();
        for l in src {
            s.push_str(&l.text);
            s.push('\n');
        }
        s
    }
}
