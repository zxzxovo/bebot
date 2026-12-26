use std::collections::VecDeque;
use std::fmt;
use std::fs::{self, File, OpenOptions};
use std::io::{self, Write};
use std::path::PathBuf;
use std::sync::{Arc, Mutex, mpsc::{self, RecvTimeoutError, SyncSender}};
use std::thread;
use std::time::{Duration, Instant};

use chrono::{DateTime, Local, NaiveDate, Utc};
use tracing::{Event, Level, Subscriber, field::{Field, Visit}};
use tracing_subscriber::{Layer, layer::Context};

use crate::types::SystemLogEntryDto;

const MAX_LOG_ENTRIES: usize = 200;
const FILE_QUEUE_CAPACITY: usize = 256;
const RETENTION_DAYS: i64 = 7;
const FILE_RETRY_INTERVAL: Duration = Duration::from_secs(60);

#[derive(Clone)]
pub struct LogStore {
    started_at: DateTime<Utc>,
    entries: Arc<Mutex<VecDeque<SystemLogEntryDto>>>,
}

impl LogStore {
    pub fn new() -> Self {
        Self { started_at: Utc::now(), entries: Arc::new(Mutex::new(VecDeque::with_capacity(MAX_LOG_ENTRIES))) }
    }
    pub fn started_at(&self) -> DateTime<Utc> { self.started_at }
    fn push(&self, entry: SystemLogEntryDto) {
        if let Ok(mut guard) = self.entries.lock() {
            if guard.len() >= MAX_LOG_ENTRIES { guard.pop_front(); }
            guard.push_back(entry);
        }
    }
    pub fn recent(&self, limit: usize) -> Vec<SystemLogEntryDto> {
        self.entries.lock().map(|g| g.iter().rev().take(limit).cloned().collect()).unwrap_or_default()
    }
}

pub struct RingLogLayer {
    store: LogStore,
    console: Option<Mutex<Box<dyn Write + Send>>>,
    file: Option<SyncSender<FileLine>>,
}

impl RingLogLayer {
    pub fn new(store: LogStore) -> Self { Self { store, console: None, file: None } }
    pub fn with_outputs(mut self, console: impl Write + Send + 'static, directory: PathBuf) -> Self {
        self.console = Some(Mutex::new(Box::new(console)));
        self.file = start_file_writer(directory).ok();
        self
    }
}

struct FileLine { day: NaiveDate, text: String }

fn start_file_writer(directory: PathBuf) -> io::Result<SyncSender<FileLine>> {
    let (send, receive) = mpsc::sync_channel::<FileLine>(FILE_QUEUE_CAPACITY);
    let mut log = RollingFile::new(directory, Local::now().date_naive());
    thread::Builder::new().name("bebot-log-file".into()).spawn(move || loop {
        match receive.recv_timeout(Duration::from_secs(60)) {
            Ok(line) => { log.rotate(line.day); log.write(&line.text); }
            Err(RecvTimeoutError::Timeout) => log.rotate(Local::now().date_naive()),
            Err(RecvTimeoutError::Disconnected) => break,
        }
    })?;
    Ok(send)
}

struct RollingFile { directory: PathBuf, day: NaiveDate, file: Option<File>, retry_at: Option<Instant> }

impl RollingFile {
    fn new(directory: PathBuf, day: NaiveDate) -> Self {
        let mut log = Self { directory, day, file: None, retry_at: None };
        log.open_day();
        log
    }
    fn rotate(&mut self, day: NaiveDate) {
        if day != self.day || self.retry_at.is_some_and(|at| Instant::now() >= at) {
            self.day = day;
            self.open_day();
        }
    }
    fn open_day(&mut self) {
        self.file = None;
        let _ = fs::create_dir_all(&self.directory);
        if let Ok(entries) = fs::read_dir(&self.directory) {
            for entry in entries.flatten() {
                let name = entry.file_name();
                let Some(date) = name.to_str().and_then(|n| n.strip_prefix("bebot-")?.strip_suffix(".log")).filter(|d| d.len() == 10) else { continue; };
                if let Ok(day) = NaiveDate::parse_from_str(date, "%Y-%m-%d")
                    && day.to_string() == date && (self.day - day).num_days() > RETENTION_DAYS
                    && entry.file_type().is_ok_and(|k| k.is_file())
                {
                    let _ = fs::remove_file(entry.path());
                }
            }
        }
        self.file = OpenOptions::new().create(true).append(true).open(self.directory.join(format!("bebot-{}.log", self.day))).ok();
        self.retry_at = self.file.is_none().then(|| Instant::now() + FILE_RETRY_INTERVAL);
    }
    fn write(&mut self, line: &str) {
        if let Some(file) = &mut self.file && file.write_all(line.as_bytes()).is_err() {
            self.file = None;
            self.retry_at = Some(Instant::now() + FILE_RETRY_INTERVAL);
        }
    }
}

#[derive(Default)]
struct MessageVisitor { message: String, fields: Vec<String> }

impl MessageVisitor {
    fn finish(self) -> String {
        if self.fields.is_empty() { self.message }
        else if self.message.is_empty() { self.fields.join(" · ") }
        else { format!("{} ({})", self.message, self.fields.join(", ")) }
    }
    fn record_value(&mut self, name: &str, value: &str) {
        let value = redact_secrets(value);
        if name == "message" { self.message = value; } else { self.fields.push(format!("{name}={value}")); }
    }
}

impl Visit for MessageVisitor {
    fn record_debug(&mut self, field: &Field, value: &dyn fmt::Debug) {
        if !is_sensitive_field(field.name()) { self.record_value(field.name(), format!("{value:?}").trim_matches('"')); }
    }
    fn record_str(&mut self, field: &Field, value: &str) {
        if !is_sensitive_field(field.name()) { self.record_value(field.name(), value); }
    }
}

impl<S: Subscriber> Layer<S> for RingLogLayer {
    fn on_event(&self, event: &Event<'_>, _ctx: Context<'_, S>) {
        let (meta, target) = (event.metadata(), event.metadata().target());
        if matches!(target.split("::").next(), Some("tungstenite" | "tokio_tungstenite")) { return; }
        let in_ring = (target == "be_bot" || target.starts_with("be_bot::")) && !matches!(*meta.level(), Level::TRACE | Level::DEBUG);
        if !in_ring && self.console.is_none() && self.file.is_none() { return; }

        let mut visitor = MessageVisitor::default();
        event.record(&mut visitor);
        let message = visitor.finish();
        if message.trim().is_empty() { return; }

        let now = Local::now();
        if self.console.is_some() || self.file.is_some() {
            let line = format!("{} {:5} {target}: {message}\n", now.format("%Y-%m-%dT%H:%M:%S%.3f%:z"), meta.level());
            if let Some(console) = &self.console && let Ok(mut c) = console.lock() { let _ = c.write_all(line.as_bytes()); }
            if let Some(file) = &self.file { let _ = file.try_send(FileLine { day: now.date_naive(), text: line }); }
        }
        if in_ring {
            self.store.push(SystemLogEntryDto {
                timestamp: now.format("%H:%M:%S").to_string(), level: meta.level().as_str().to_lowercase(),
                target: target.trim_start_matches("be_bot::").to_string(), message,
            });
        }
    }
}

fn is_sensitive_field(name: &str) -> bool {
    let lower = name.to_ascii_lowercase();
    ["password", "token", "secret", "api_key", "api-key", "authorization", "cookie"].iter().any(|p| lower.contains(p))
        || matches!(lower.as_str(), "key" | "headers" | "body" | "request_body" | "response_body" | "content" | "text" | "prompt" | "raw_message")
}

pub(crate) fn redact_secrets(input: &str) -> String {
    let (mut out, mut copied, mut chars) = (String::with_capacity(input.len()), 0, input.char_indices().peekable());
    while let Some((pos, _)) = chars.next() {
        if pos > 0 && is_token_char(input.as_bytes()[pos - 1]) { continue; }
        let Some((start, end)) = secret_range(&input[pos..]) else { continue; };
        out.push_str(&input[copied..pos + start]);
        out.push_str("[REDACTED]");
        copied = pos + end;
        while chars.next_if(|&(next, _)| next < copied).is_some() {}
    }
    out.push_str(&input[copied..]);
    out
}

fn is_token_char(c: u8) -> bool { c.is_ascii_alphanumeric() || matches!(c, b'-' | b'_') }

fn secret_range(s: &str) -> Option<(usize, usize)> {
    let starts = |p: &str| s.get(..p.len()).is_some_and(|h| h.eq_ignore_ascii_case(p));
    let bytes = s.as_bytes();
    let tok = |from: usize| bytes[from..].iter().take_while(|&&c| is_token_char(c)).count();
    if starts("sk-") { let len = tok(3); return (len > 0).then_some((0, 3 + len)); }
    if starts("bot") {
        let colon = 3 + bytes[3..].iter().take_while(|c| c.is_ascii_digit()).count();
        if colon > 3 && bytes.get(colon) == Some(&b':') {
            let len = tok(colon + 1);
            return (len > 0).then_some((0, colon + 1 + len));
        }
    }
    if starts("Bearer") && matches!(bytes.get(6), Some(b' ' | b'\t')) {
        let start = 6 + bytes[6..].iter().take_while(|c| matches!(c, b' ' | b'\t')).count();
        let len = bytes[start..].iter().take_while(|&&c| is_token_char(c) || b".~+/=".contains(&c)).count();
        return (len > 0).then_some((start, start + len));
    }
    for prefix in ["access_token=", "api_key=", "key=", "token="] {
        if starts(prefix) {
            let start = prefix.len();
            let len = s[start..].find(|c: char| c.is_whitespace() || "&#\"'<>".contains(c)).unwrap_or(s.len() - start);
            return (len > 0).then_some((start, start + len));
        }
    }
    None
}

pub fn format_uptime(started_at: DateTime<Utc>) -> String {
    let secs = (Utc::now() - started_at).num_seconds().max(0);
    let (days, hours, mins) = (secs / 86400, (secs % 86400) / 3600, (secs % 3600) / 60);
    if days > 0 { format!("{days} 天 {hours} 小时") }
    else if hours > 0 { format!("{hours} 小时 {mins} 分") }
    else if mins > 0 { format!("{mins} 分钟") }
    else { format!("{secs} 秒") }
}

#[cfg(test)]
mod tests {
    use super::*;
    use tracing_subscriber::layer::SubscriberExt;

    struct TestDir(PathBuf);
    impl TestDir {
        fn new() -> Self {
            let dir = std::env::temp_dir().join(format!("bebot-log-test-{}", uuid::Uuid::new_v4()));
            fs::create_dir(&dir).unwrap();
            Self(dir)
        }
    }
    impl Drop for TestDir { fn drop(&mut self) { let _ = fs::remove_dir_all(&self.0); } }

    #[derive(Clone, Default)]
    struct TestConsole(Arc<Mutex<Vec<u8>>>);
    impl Write for TestConsole {
        fn write(&mut self, bytes: &[u8]) -> io::Result<usize> { self.0.lock().unwrap().write(bytes) }
        fn flush(&mut self) -> io::Result<()> { Ok(()) }
    }
    impl TestConsole { fn text(&self) -> String { String::from_utf8(self.0.lock().unwrap().clone()).unwrap() } }

    #[test]
    fn redacts_all_log_outputs() {
        let (dir, console, store) = (TestDir::new(), TestConsole::default(), LogStore::new());
        let subscriber = tracing_subscriber::registry().with(RingLogLayer::new(store.clone()).with_outputs(console.clone(), dir.0.clone()));
        tracing::subscriber::with_default(subscriber, || {
            tracing::trace!(target: "tungstenite::protocol", "fake private WebSocket frame");
            tracing::info!(
                request = ?"https://example.invalid/?key=fake%20value&token=fake-1&token=fake-2#fragment",
                authorization = "mock-authorization-field", password = "mock-password-field", body = "mock-private-chat-body",
                "测试 sk-fake-a sk-fake-b Bearer YWJj/ZA== bEaReR\ttoy-2 https://example.invalid/bot000:fake-a/send /bot001:fake-b/get ?access_token=toy&api_key=toy1&KEY=toy2&api_key=toy3 ok bot:ready task-name"
            );
        });
        let expected = "测试 [REDACTED] [REDACTED] Bearer [REDACTED] bEaReR\t[REDACTED] https://example.invalid/[REDACTED]/send /[REDACTED]/get ?access_token=[REDACTED]&api_key=[REDACTED]&KEY=[REDACTED]&api_key=[REDACTED] ok bot:ready task-name (request=https://example.invalid/?key=[REDACTED]&token=[REDACTED]&token=[REDACTED]#fragment)";
        assert_eq!(store.recent(10).len(), 1);
        assert_eq!(store.recent(1)[0].message, expected);
        let console = console.text();
        assert_eq!(console.lines().count(), 1);
        assert!(console.ends_with(&format!(": {expected}\n")));
        let (deadline, path) = (Instant::now() + Duration::from_secs(3), dir.0.join(format!("bebot-{}.log", &console[..10])));
        let file = loop {
            if let Ok(line) = fs::read_to_string(&path) && line.ends_with('\n') { break line; }
            assert!(Instant::now() < deadline, "sanitized log not written to {path:?}");
            thread::sleep(Duration::from_millis(10));
        };
        assert_eq!(file, console);
    }

    #[test]
    fn cleans_at_startup_and_rollover() {
        let (dir, day) = (TestDir::new(), NaiveDate::from_ymd_opt(2025, 1, 9).unwrap());
        let (expired, boundary, today, unrelated, non_file) = (
            dir.0.join("bebot-2025-01-01.log"), dir.0.join("bebot-2025-01-02.log"),
            dir.0.join("bebot-2025-01-09.log"), dir.0.join("bebot-2025-01-01.log.bak"), dir.0.join("bebot-2024-12-31.log"),
        );
        fs::create_dir(&non_file).unwrap();
        for f in [&expired, &boundary, &unrelated, &today] { fs::write(f, "existing\n").unwrap(); }
        let mut log = RollingFile::new(dir.0.clone(), day);
        assert!(!expired.exists() && boundary.is_file());
        log.write("day 1\n");
        log.rotate(day.succ_opt().unwrap());
        log.write("day 2\n");
        assert!(!boundary.exists() && unrelated.is_file() && non_file.is_dir());
        assert_eq!(fs::read_to_string(today).unwrap(), "existing\nday 1\n");
        assert_eq!(fs::read_to_string(dir.0.join("bebot-2025-01-10.log")).unwrap(), "day 2\n");
    }

    #[test]
    fn same_day_recovery_is_rate_limited_after_open_and_write_errors() {
        let (dir, day) = (TestDir::new(), NaiveDate::from_ymd_opt(2025, 1, 9).unwrap());
        let path = dir.0.join("logs");
        fs::write(&path, "blocked").unwrap();
        let mut writer = RollingFile::new(path.clone(), day);
        fs::remove_file(&path).unwrap();
        writer.rotate(day);
        assert!(!path.exists(), "do not hammer the disk for each incoming line");
        writer.retry_at = Some(Instant::now());
        writer.rotate(day);
        writer.write("open recovered\n");
        let output = path.join("bebot-2025-01-09.log");
        assert_eq!(fs::read_to_string(&output).unwrap(), "open recovered\n");
        writer.file = Some(File::open(&output).unwrap());
        writer.write("not writable\n");
        writer.rotate(day);
        assert!(writer.file.is_none() && writer.retry_at.is_some());
        writer.retry_at = Some(Instant::now());
        writer.rotate(day);
        writer.write("write recovered\n");
        assert_eq!(fs::read_to_string(&output).unwrap(), "open recovered\nwrite recovered\n");
        assert!(writer.retry_at.is_none());
    }

    #[test]
    fn log_directory_failure_keeps_live_outputs() {
        let (dir, store, console) = (TestDir::new(), LogStore::new(), TestConsole::default());
        let blocked = dir.0.join("logs");
        fs::write(&blocked, "not a directory").unwrap();
        let subscriber = tracing_subscriber::registry().with(RingLogLayer::new(store.clone()).with_outputs(console.clone(), blocked.clone()));
        tracing::subscriber::with_default(subscriber, || {
            tracing::warn!("first log with unavailable disk");
            tracing::info!("chat flow continued");
        });
        let entries = store.recent(10);
        assert_eq!((entries.len(), entries[0].message.as_str()), (2, "chat flow continued"));
        let console = console.text();
        assert_eq!(console.lines().count(), 2);
        assert!(console.ends_with(": chat flow continued\n"));
        assert_eq!(fs::read_to_string(blocked).unwrap(), "not a directory");
    }
}
