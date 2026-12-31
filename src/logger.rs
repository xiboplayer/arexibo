// Xibo player Rust implementation, (c) 2022-2024 Georg Brandl.
// Licensed under the GNU AGPL, version 3 or later.

//! Xibo logger.

use log::{Level, LevelFilter};
use time::OffsetDateTime;
use parking_lot::Mutex;

/// A single cached log entry.
pub struct LogEntry {
    pub date: OffsetDateTime,
    pub category: &'static str,
    pub message: String,
}


static LOG_ENTRIES: Mutex<Vec<LogEntry>> = Mutex::new(Vec::new());

/// Level for the console without --debug, and for the CMS while it did not send
/// a (valid) one.
const DEFAULT_LEVEL: LevelFilter = LevelFilter::Info;

/// Level for the console.
static CONSOLE_LEVEL: Mutex<LevelFilter> = Mutex::new(DEFAULT_LEVEL);

/// Level for the entries sent to the CMS, None until there are settings from it.
static CMS_LEVEL: Mutex<Option<LevelFilter>> = Mutex::new(None);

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
        if record.level() <= *CONSOLE_LEVEL.lock() {
            println!("{:5}: [{}] {}", record.level(), path, record.args());
        }

        // add to stashed entries for submission to CMS
        if record.level() > CMS_LEVEL.lock().unwrap_or(DEFAULT_LEVEL) {
            return;
        }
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

/// Set the level for the console, which the CMS can't change.
pub fn set_console_level(debug: bool) {
    let level = if debug { LevelFilter::Debug } else { DEFAULT_LEVEL };
    *CONSOLE_LEVEL.lock() = level;
    log::set_max_level(level);
}

/// Apply the level from the CMS settings to the entries sent to the CMS.
pub fn set_cms_level(name: &str) {
    let parsed = parse_cms_level(name);
    let level = parsed.unwrap_or(DEFAULT_LEVEL);
    let previous = CMS_LEVEL.lock().replace(level);
    if previous.is_none() {
        // entries from startup were added before the level was known
        LOG_ENTRIES.lock().retain(|e| e.category.parse().is_ok_and(|l: Level| l <= level));
    }
    log::set_max_level(level.max(*CONSOLE_LEVEL.lock()));
    if parsed.is_none() && !name.is_empty() {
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
    use std::{env, process::Command};
    use super::*;

    const CHILD: &str = "AREXIBO_TEST_LOG_LEVELS";

    /// Apply the given CMS levels in turn, then log a line of each level.
    /// Returns the initials of the levels that reached the console, and of
    /// those queued for the CMS.
    ///
    /// The levels are global and the console can only be read from outside, so
    /// this runs the test again in a process of its own.
    fn log_in_child(debug: bool, cms_levels: &[&str]) -> (String, String) {
        let out = Command::new(env::current_exe().unwrap())
            .args(["--exact", "logger::tests::console_and_cms_levels", "--nocapture"])
            .env(CHILD, format!("{debug},{}", cms_levels.join(",")))
            .output().unwrap();
        assert!(out.status.success(), "{out:?}");
        let out = String::from_utf8(out.stdout).unwrap();
        let (_, lines) = out.split_once("-- console\n").expect(&out);
        let (console, queued) = lines.split_once("-- queued ").expect(&out);
        (console.lines().map(|line| &line[..1]).collect(),
         queued.lines().next().unwrap().into())
    }

    fn child(args: &str) {
        let (debug, cms_levels) = args.split_once(',').unwrap();
        log::set_logger(&Logger).unwrap();
        set_console_level(debug == "true");
        cms_levels.split(',').for_each(set_cms_level);

        pop_entries();
        println!("\n-- console");
        log::error!("line");
        log::warn!("line");
        log::info!("line");
        log::debug!("line");
        log::trace!("line");
        let queued = pop_entries().iter().map(|e| &e.category[..1]).collect::<String>();
        println!("-- queued {queued}");

        // without a connection nothing takes the entries out
        for _ in 0..5000 {
            log::error!("line");
        }
        assert!(pop_entries().len() <= 1001);
    }

    #[test]
    fn console_and_cms_levels() {
        if let Ok(args) = env::var(CHILD) {
            return child(&args);
        }
        for (debug, cms_levels, console, queued) in [
            (false, &["error"][..], "EWI", "E"),
            (false, &["warning"], "EWI", "EW"),
            (false, &["info"], "EWI", "EWI"),
            (false, &["debug"], "EWI", "EWID"),
            (false, &["audit"], "EWI", "EWID"),
            (false, &["off"], "EWI", ""),
            // no usable level
            (false, &[""], "EWI", "EWI"),
            (false, &["loud"], "EWI", "EWI"),
            // the last one counts
            (false, &["error", "audit"], "EWI", "EWID"),
            (false, &["audit", "error"], "EWI", "E"),
            (false, &["error", ""], "EWI", "EWI"),
            // --debug is for the console only
            (true, &["error"], "EWID", "E"),
            (true, &["debug"], "EWID", "EWID"),
        ] {
            assert_eq!(log_in_child(debug, cms_levels), (console.into(), queued.into()),
                       "debug {debug}, CMS {cms_levels:?}");
        }
    }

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
