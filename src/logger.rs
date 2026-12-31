// Xibo player Rust implementation, (c) 2022-2024 Georg Brandl.
// Licensed under the GNU AGPL, version 3 or later.

//! Xibo logger.

use std::sync::atomic::{AtomicBool, Ordering};
use log::LevelFilter;
use time::OffsetDateTime;
use parking_lot::Mutex;

/// A single cached log entry.
pub struct LogEntry {
    pub date: OffsetDateTime,
    pub category: &'static str,
    pub message: String,
}


static LOG_ENTRIES: Mutex<Vec<LogEntry>> = Mutex::new(Vec::new());

/// Level to use while the CMS did not send a (valid) one.
const DEFAULT_LEVEL: LevelFilter = LevelFilter::Info;

/// Whether debug logging was requested on the command line.
static FORCE_DEBUG: AtomicBool = AtomicBool::new(false);

/// Xibo logger, logs to console and stores entries for transfer to
/// the display.
pub struct Logger;

impl log::Log for Logger {
    fn enabled(&self, _: &log::Metadata) -> bool {
        true
    }

    fn log(&self, record: &log::Record) {
        // filter out messages not from our modules
        let path = record.module_path().unwrap_or("");
        if !path.starts_with("arexibo") {
            return;
        }

        // print to console
        println!("{:5}: [{}] {}", record.level(), path, record.args());

        // add to stashed entries for submission to CMS
        let mut entries = LOG_ENTRIES.lock();
        // avoid taking up arbitrary amounts of memory
        if entries.len() > 1000 {
            entries.drain(0..500).for_each(drop);
        }
        entries.push(LogEntry {
            date: OffsetDateTime::now_local().unwrap(),
            category: record.level().as_str(),
            message: record.args().to_string(),
        });
    }

    fn flush(&self) {}
}

/// Set the level to use until the CMS sends one.  With `debug`, it is fixed to
/// debug and the CMS can't change it.
pub fn set_initial_level(debug: bool) {
    FORCE_DEBUG.store(debug, Ordering::Relaxed);
    log::set_max_level(if debug { LevelFilter::Debug } else { DEFAULT_LEVEL });
}

/// Apply the level from the CMS settings, unless overridden on the command line.
pub fn set_cms_level(name: &str) {
    if FORCE_DEBUG.load(Ordering::Relaxed) {
        return;
    }
    let level = parse_cms_level(name);
    log::set_max_level(level.unwrap_or(DEFAULT_LEVEL));
    if level.is_none() && !name.is_empty() {
        log::warn!("unknown log level {name:?} in CMS settings, using {DEFAULT_LEVEL}");
    }
}

/// Map the CMS names, which are the syslog ones plus "audit" and "off".
fn parse_cms_level(name: &str) -> Option<LevelFilter> {
    Some(match &*name.to_ascii_lowercase() {
        "off" => LevelFilter::Off,
        // there is nothing above "error" here
        "emergency" | "alert" | "critical" | "error" => LevelFilter::Error,
        "warning" => LevelFilter::Warn,
        // the CMS records messages of our info level as "notice"
        "notice" | "info" => LevelFilter::Info,
        // "audit" is sent while logging is elevated for the display
        "debug" | "audit" => LevelFilter::Debug,
        _ => return None,
    })
}

pub fn pop_entries() -> Vec<LogEntry> {
    std::mem::take(&mut LOG_ENTRIES.lock())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cms_level_names() {
        for (name, level) in [
            ("emergency", LevelFilter::Error),
            ("alert", LevelFilter::Error),
            ("critical", LevelFilter::Error),
            ("error", LevelFilter::Error),
            ("warning", LevelFilter::Warn),
            ("notice", LevelFilter::Info),
            ("info", LevelFilter::Info),
            ("debug", LevelFilter::Debug),
            ("audit", LevelFilter::Debug),
            ("off", LevelFilter::Off),
            ("Error", LevelFilter::Error),
        ] {
            assert_eq!(parse_cms_level(name), Some(level), "{name}");
        }
        assert_eq!(parse_cms_level(""), None);
        assert_eq!(parse_cms_level("loud"), None);
    }
}
