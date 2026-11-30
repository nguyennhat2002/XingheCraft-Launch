use arboard::Clipboard;
use chrono::{SecondsFormat, Utc};
use log::{Level, LevelFilter, Log, Metadata, Record};
use std::fs::{self, File, OpenOptions};
use std::io::{self, Read, Seek, SeekFrom, Write};
use std::panic;
use std::path::{Path, PathBuf};
use std::sync::{Mutex, OnceLock};

const MAX_LOG_BYTES: u64 = 512 * 1024;
const MAX_LOG_LINE_BYTES: usize = 4 * 1024;
const MAX_SNAPSHOT_BYTES: usize = 128 * 1024;
const MAX_SNAPSHOT_METADATA_BYTES: usize = 64 * 1024;
const MAX_SNAPSHOT_FIELD_BYTES: usize = 16 * 1024;
const MAX_LOG_TAIL_BYTES: usize = 128 * 1024;
const MAX_LOG_TAIL_LINES: usize = 200;
const SENSITIVE_HEADERS: &[&str] = &[
    "authorization",
    "proxy-authorization",
    "www-authenticate",
    "cookie",
    "set-cookie",
    "x-api-key",
    "api-key",
    "x-auth-token",
    "x-access-token",
    "x-amz-security-token",
    "x-goog-api-key",
    "clipboard",
    "clipboard contents",
    "clipboard content",
    "clipboard text",
    "clipboard data",
];

/// Caller-supplied diagnostic metadata. No state file or environment is read to
/// fill these fields; Task 8 should project its current in-memory values here.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Snapshot {
    pub app_version: String,
    pub os: String,
    pub architecture: String,
    pub settings: String,
    pub updater_intent: String,
    pub updater_phase: String,
    pub updater_status: String,
    pub updater_tag: String,
    pub last_check: String,
    pub pending_msi_removals: String,
    /// Bounded log text supplied by the caller, normally from `read_log_tail`.
    pub log_tail: String,
}

/// Process-wide logger availability and its most recent redacted error.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct LoggerStatus {
    pub initialized: bool,
    pub log_dir: Option<PathBuf>,
    pub last_error: Option<String>,
}

/// Independent save and clipboard outcomes. `copied` is true only when
/// `arboard::Clipboard::set_text` (or the private injected boundary) succeeds.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ExportResult {
    pub snapshot_path: Option<PathBuf>,
    pub copied: bool,
    pub error: Option<String>,
}

trait LogWriter: Send {
    fn write_all(&mut self, bytes: &[u8]) -> io::Result<()>;
    fn metadata(&self) -> io::Result<fs::Metadata>;
    fn flush(&mut self) -> io::Result<()>;
}

impl LogWriter for File {
    fn write_all(&mut self, bytes: &[u8]) -> io::Result<()> {
        <File as Write>::write_all(self, bytes)
    }

    fn metadata(&self) -> io::Result<fs::Metadata> {
        File::metadata(self)
    }

    fn flush(&mut self) -> io::Result<()> {
        <File as Write>::flush(self)
    }
}

struct LogState {
    file: Box<dyn LogWriter>,
    current_bytes: u64,
    size_unknown: bool,
    log_dir: PathBuf,
    data_dir: PathBuf,
    last_error: Option<String>,
}

impl LogState {
    fn open(data_dir: &Path) -> Result<Self, String> {
        Self::open_in(&data_dir.join("logs"), data_dir)
    }

    fn open_in(log_dir: &Path, data_dir: &Path) -> Result<Self, String> {
        fs::create_dir_all(log_dir).map_err(|error| {
            redact(&format!("log directory creation failed: {error}"), data_dir)
        })?;
        let path = log_dir.join("launcher.log");
        let file = OpenOptions::new()
            .create(true)
            .append(true)
            .open(&path)
            .map_err(|error| redact(&format!("log open failed: {error}"), data_dir))?;
        let current_bytes = file
            .metadata()
            .map_err(|error| redact(&format!("log metadata failed: {error}"), data_dir))?
            .len();
        Ok(Self {
            file: Box::new(file),
            current_bytes,
            size_unknown: false,
            log_dir: log_dir.to_path_buf(),
            data_dir: data_dir.to_path_buf(),
            last_error: None,
        })
    }

    fn reconcile_size(&mut self) -> io::Result<()> {
        self.current_bytes = self.file.metadata()?.len();
        self.size_unknown = false;
        Ok(())
    }

    fn append(&mut self, line: &str, max_bytes: u64) -> Result<(), String> {
        if self.size_unknown
            && let Err(error) = self.reconcile_size()
        {
            let error = redact(
                &format!("log size reconciliation failed: {error}"),
                &self.data_dir,
            );
            self.last_error = Some(error.clone());
            return Err(error);
        }
        let line = truncate_utf8(line, usize::try_from(max_bytes).unwrap_or(usize::MAX));
        if !line.is_empty() && self.current_bytes + line.len() as u64 > max_bytes {
            self.rotate().map_err(|error| {
                let error = redact(&error, &self.data_dir);
                self.last_error = Some(error.clone());
                error
            })?;
        }
        if let Err(error) = self.file.write_all(line.as_bytes()) {
            self.size_unknown = true;
            let _ = self.reconcile_size();
            let error = redact(&format!("log write failed: {error}"), &self.data_dir);
            self.last_error = Some(error.clone());
            return Err(error);
        }
        self.current_bytes += line.len() as u64;
        Ok(())
    }

    fn rotate(&mut self) -> Result<(), String> {
        let current = self.log_dir.join("launcher.log");
        let first = self.log_dir.join("launcher.log.1");
        let second = self.log_dir.join("launcher.log.2");

        match fs::remove_file(&second) {
            Ok(()) => {}
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
            Err(error) => return Err(format!("log rotate failed removing oldest file: {error}")),
        }
        if first.exists() {
            fs::rename(&first, &second)
                .map_err(|error| format!("log rotate failed moving first file: {error}"))?;
        }
        fs::rename(&current, &first)
            .map_err(|error| format!("log rotate failed moving current file: {error}"))?;
        match OpenOptions::new()
            .create_new(true)
            .append(true)
            .open(&current)
        {
            Ok(file) => {
                self.file = Box::new(file);
                self.current_bytes = 0;
                self.size_unknown = false;
                Ok(())
            }
            Err(error) => {
                // Preserve the just-rotated current log if possible. The open
                // file handle remains owned by LogState throughout rotation.
                let _ = fs::rename(&first, &current);
                if second.exists() {
                    let _ = fs::rename(&second, &first);
                }
                Err(format!("log rotate failed opening current file: {error}"))
            }
        }
    }
}

struct RollingLog {
    state: LogState,
    max_bytes: u64,
}

impl RollingLog {
    fn new(log_dir: &Path, max_bytes: u64) -> Result<Self, String> {
        if max_bytes == 0 {
            return Err("log size limit must be positive".into());
        }
        Ok(Self {
            state: LogState::open_in(log_dir, log_dir)?,
            max_bytes,
        })
    }

    fn append(&mut self, line: &str) -> Result<(), String> {
        self.state.append(line, self.max_bytes)
    }
}

static STATE: OnceLock<Mutex<LogState>> = OnceLock::new();
static LOGGER_STATUS: OnceLock<Mutex<LoggerStatus>> = OnceLock::new();

fn store_logger_status(status: LoggerStatus) {
    let slot = LOGGER_STATUS.get_or_init(|| Mutex::new(status.clone()));
    let mut current = slot.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
    *current = status;
}

struct LauncherLogger;

impl Log for LauncherLogger {
    fn enabled(&self, metadata: &Metadata<'_>) -> bool {
        metadata.level() <= Level::Info
    }

    fn log(&self, record: &Record<'_>) {
        if !self.enabled(record.metadata()) {
            return;
        }
        let Some(state) = STATE.get() else {
            return;
        };
        let Ok(mut state) = state.try_lock() else {
            return;
        };
        let message = redact(&record.args().to_string(), &state.data_dir);
        let line = format_log_line(record.level(), record.target(), &message);
        if let Err(error) = state.append(&line, MAX_LOG_BYTES) {
            state.last_error = Some(redact(&error, &state.log_dir));
        }
    }

    fn flush(&self) {
        if let Some(state) = STATE.get()
            && let Ok(mut state) = state.try_lock()
        {
            let _ = state.file.flush();
        }
    }
}

/// Creates `<data_dir>/logs`, installs the process-wide Info logger and chains
/// a nonblocking panic logger to the previous panic hook. Safe to call again
/// after a successful initialization; failures are returned and exposed by
/// `status`. Ordinary startup owns the decision to call this function.
pub fn init(data_dir: &Path) -> Result<LoggerStatus, String> {
    if STATE.get().is_some() {
        let current = status();
        return if current.initialized {
            Ok(current)
        } else {
            Err(current
                .last_error
                .unwrap_or_else(|| "diagnostics logger is unavailable".into()))
        };
    }

    let log_dir = data_dir.join("logs");
    let state = match LogState::open(data_dir) {
        Ok(state) => state,
        Err(error) => {
            let status = LoggerStatus {
                initialized: false,
                log_dir: Some(log_dir),
                last_error: Some(error.clone()),
            };
            store_logger_status(status.clone());
            return Err(error);
        }
    };
    if STATE.set(Mutex::new(state)).is_err() {
        return Ok(status());
    }

    let installation_error = log::set_logger(&LauncherLogger).err();
    let status = LoggerStatus {
        initialized: installation_error.is_none(),
        log_dir: Some(log_dir),
        last_error: installation_error
            .as_ref()
            .map(|error| redact(&format!("logger installation failed: {error}"), data_dir)),
    };
    store_logger_status(status.clone());
    if !status.initialized {
        return Err(status
            .last_error
            .clone()
            .unwrap_or_else(|| "logger installation failed".into()));
    }

    log::set_max_level(LevelFilter::Info);
    let previous_hook = panic::take_hook();
    panic::set_hook(Box::new(move |info| {
        log::error!(target: "panic", "panic: {info}");
        previous_hook(info);
    }));
    Ok(status)
}

/// Returns logger status without waiting for a log write already in progress.
pub fn status() -> LoggerStatus {
    let mut status = LOGGER_STATUS
        .get()
        .and_then(|status| status.try_lock().ok())
        .map(|status| status.clone())
        .unwrap_or_default();
    if let Some(state) = STATE.get()
        && let Ok(state) = state.try_lock()
        && state.last_error.is_some()
    {
        status.last_error = state.last_error.clone();
    }
    status
}

fn format_log_line(level: Level, target: &str, message: &str) -> String {
    let timestamp = Utc::now().to_rfc3339_opts(SecondsFormat::Millis, true);
    let line = format!(
        "{timestamp} {} {}: {}",
        level.as_str(),
        sanitize_inline(target),
        sanitize_inline(message)
    );
    let mut bounded = truncate_utf8(&line, MAX_LOG_LINE_BYTES - 1).to_owned();
    bounded.push('\n');
    bounded
}

/// Redacts paths, URL userinfo/query/fragment, sensitive headers, credentials,
/// tokens and labeled clipboard content. It deliberately does not log or
/// persist the environment values used as additional path roots.
pub fn redact(text: &str, data_dir: &Path) -> String {
    let text = redact_known_paths(text, data_dir);
    let text = redact_urls(&text);
    let text = redact_auth_schemes(&text);
    let text = redact_headers(&text);
    let text = redact_assignments(&text);
    redact_path_tokens(&text)
}

fn sanitize_inline(text: &str) -> String {
    let mut result = String::with_capacity(text.len());
    for character in text.chars() {
        match character {
            '\n' => result.push_str("\\n"),
            '\r' => result.push_str("\\r"),
            '\t' => result.push_str("\\t"),
            character if character.is_control() || matches!(character, '\u{2028}' | '\u{2029}') => {
                result.push_str(&format!("\\u{:04x}", character as u32));
            }
            character => result.push(character),
        }
    }
    result
}

fn truncate_utf8(text: &str, max_bytes: usize) -> &str {
    if text.len() <= max_bytes {
        return text;
    }
    let mut end = max_bytes;
    while !text.is_char_boundary(end) {
        end -= 1;
    }
    &text[..end]
}

fn find_ascii_case_insensitive(text: &str, needle: &str, from: usize) -> Option<usize> {
    if needle.is_empty() {
        return Some(from.min(text.len()));
    }
    let bytes = text.as_bytes();
    let bytes = bytes.get(from..)?;
    bytes
        .windows(needle.len())
        .enumerate()
        .find_map(|(offset, window)| {
            (window.eq_ignore_ascii_case(needle.as_bytes()) && text.is_char_boundary(from + offset))
                .then_some(offset)
        })
        .map(|offset| from + offset)
}

fn replace_ascii_case_insensitive(text: &str, needle: &str, replacement: &str) -> String {
    let Some(mut found) = find_ascii_case_insensitive(text, needle, 0) else {
        return text.to_owned();
    };
    let mut result = String::with_capacity(text.len());
    let mut copied = 0;
    while found < text.len() {
        result.push_str(&text[copied..found]);
        result.push_str(replacement);
        copied = found + needle.len();
        let Some(next) = find_ascii_case_insensitive(text, needle, copied) else {
            break;
        };
        found = next;
    }
    result.push_str(&text[copied..]);
    result
}

fn windows_path_char_eq(left: char, right: char) -> bool {
    if matches!(left, '/' | '\\') && matches!(right, '/' | '\\') {
        true
    } else {
        left.to_lowercase().eq(right.to_lowercase())
    }
}

fn windows_root_end(text: &str, start: usize, root: &str) -> Option<usize> {
    let mut end = start;
    for expected in root.chars() {
        let actual = text[end..].chars().next()?;
        if !windows_path_char_eq(actual, expected) {
            return None;
        }
        end += actual.len_utf8();
    }
    Some(end)
}

fn replace_windows_case_insensitive(text: &str, needle: &str, replacement: &str) -> String {
    if needle.is_empty() {
        return text.to_owned();
    }
    let mut result = String::with_capacity(text.len());
    let mut copied = 0;
    for (found, _) in text.char_indices() {
        if found < copied {
            continue;
        }
        if let Some(end) = windows_root_end(text, found, needle) {
            result.push_str(&text[copied..found]);
            result.push_str(replacement);
            copied = end;
        }
    }
    result.push_str(&text[copied..]);
    result
}

fn redact_known_paths(text: &str, data_dir: &Path) -> String {
    let mut roots: Vec<(String, &str)> = Vec::new();
    let data_owned = data_dir.as_os_str().to_string_lossy();
    let data = data_owned.trim_end_matches(['/', '\\']);
    if !data.is_empty() && data != "." && data != ".." {
        roots.push((data.to_string(), "<data-dir>"));
    }
    for name in [
        "XINGHE_DATA_DIR",
        "USERPROFILE",
        "LOCALAPPDATA",
        "APPDATA",
        "PROGRAMFILES",
        "PROGRAMFILES(X86)",
    ] {
        if let Some(value) = std::env::var_os(name) {
            let value_owned = value.to_string_lossy();
            let value = value_owned.trim_end_matches(['/', '\\']);
            if !value.is_empty() {
                roots.push((value.to_string(), "<sensitive-path>"));
            }
        }
    }
    roots.sort_by_key(|(root, _)| std::cmp::Reverse(root.len()));
    let mut result = text.to_owned();
    for (root, replacement) in roots {
        result = replace_windows_case_insensitive(&result, &root, replacement);
    }
    for name in [
        "%USERPROFILE%",
        "%LOCALAPPDATA%",
        "%APPDATA%",
        "%PROGRAMFILES%",
        "%PROGRAMFILES(X86)%",
    ] {
        result = replace_ascii_case_insensitive(&result, name, "<sensitive-path>");
    }
    result
}

fn find_url_scheme(text: &str, from: usize) -> Option<(usize, usize)> {
    let bytes = text.as_bytes();
    let mut index = from;
    while index < bytes.len() {
        if !text.is_char_boundary(index) {
            index += 1;
            continue;
        }
        if bytes[index].is_ascii_alphabetic() {
            let mut scheme_end = index + 1;
            while scheme_end < bytes.len()
                && (bytes[scheme_end].is_ascii_alphanumeric()
                    || matches!(bytes[scheme_end], b'+' | b'-' | b'.'))
            {
                scheme_end += 1;
            }
            if bytes
                .get(scheme_end..scheme_end.saturating_add(3))
                .is_some_and(|tail| tail == b"://")
            {
                return Some((index, scheme_end + 3));
            }
        }
        index += 1;
    }
    None
}

fn redact_urls(text: &str) -> String {
    let mut result = String::with_capacity(text.len());
    let mut copied = 0;
    let mut search = 0;
    while let Some((start, scheme_end)) = find_url_scheme(text, search) {
        let mut end = scheme_end;
        while end < text.len()
            && !text.as_bytes()[end].is_ascii_whitespace()
            && !matches!(text.as_bytes()[end], b'"' | b'\'' | b'<' | b'>')
        {
            end += 1;
        }
        let url = &text[start..end];
        let authority_start = scheme_end - start;
        let authority_end = url[authority_start..]
            .find(['/', '?', '#'])
            .map_or(url.len(), |offset| authority_start + offset);
        let authority = &url[authority_start..authority_end];
        let host = authority.rsplit('@').next().unwrap_or(authority);
        let base_end = url.find(['?', '#']).unwrap_or(url.len());
        result.push_str(&text[copied..start]);
        result.push_str(&url[..authority_start]);
        result.push_str(host);
        result.push_str(&url[authority_end..base_end]);
        // The URL tail consists only of query/fragment data; never retain it.
        if url[base_end..].starts_with('?') {
            result.push_str("?[redacted]");
        }
        if url[base_end..].contains('#') {
            result.push_str("#[redacted]");
        }
        copied = end;
        search = end;
    }
    result.push_str(&text[copied..]);
    result
}

fn redact_inline_sensitive_headers(text: &str) -> String {
    let mut result = text.to_owned();
    for header in SENSITIVE_HEADERS {
        result = redact_header_name(&result, header);
    }
    result
}

fn redact_header_name(text: &str, header: &str) -> String {
    let mut result = String::with_capacity(text.len());
    let mut copied = 0;
    let mut search = 0;
    while let Some(found) = find_ascii_case_insensitive(text, header, search) {
        let boundary = found == 0
            || !(text.as_bytes()[found - 1].is_ascii_alphanumeric()
                || matches!(text.as_bytes()[found - 1], b'_' | b'-'));
        let name_end = found + header.len();
        let mut after = name_end;
        while after < text.len() && text.as_bytes()[after].is_ascii_whitespace() {
            after += 1;
        }
        if !boundary || !text.as_bytes().get(after).is_some_and(|byte| *byte == b':') {
            search = name_end;
            continue;
        }
        let mut end = after + 1;
        while end < text.len() && !matches!(text.as_bytes()[end], b'\r' | b'\n') {
            end += 1;
        }
        result.push_str(&text[copied..found]);
        result.push_str(&text[found..name_end]);
        result.push_str(": [redacted]");
        let mut copied_end = end;
        while copied_end < text.len() {
            let mut line_start = copied_end;
            if !matches!(text.as_bytes()[line_start], b'\r' | b'\n') {
                break;
            }
            line_start += if text.as_bytes()[line_start..].starts_with(b"\r\n") {
                2
            } else {
                1
            };
            let mut line_end = line_start;
            while line_end < text.len() && !matches!(text.as_bytes()[line_end], b'\r' | b'\n') {
                line_end += 1;
            }
            if !text.as_bytes()[line_start..line_end]
                .first()
                .is_some_and(u8::is_ascii_whitespace)
            {
                break;
            }
            result.push_str(&text[copied_end..line_start]);
            result.push_str("<redacted>");
            copied_end = line_end;
        }
        copied = copied_end;
        search = copied_end;
    }
    result.push_str(&text[copied..]);
    result
}

fn redact_headers(text: &str) -> String {
    let text = redact_inline_sensitive_headers(text);
    let mut result = String::with_capacity(text.len());
    let mut continued_header = false;
    for line in text.split_inclusive('\n') {
        let content = line.strip_suffix('\n').unwrap_or(line);
        let content = content.strip_suffix('\r').unwrap_or(content);
        let newline = &line[content.len()..];
        let trimmed_start = content.len() - content.trim_start_matches([' ', '\t']).len();
        let indented = trimmed_start > 0;
        if continued_header && indented {
            result.push_str(&content[..trimmed_start]);
            result.push_str("<redacted>");
            result.push_str(newline);
            continue;
        }
        continued_header = false;
        let candidate = &content[trimmed_start..];
        let name_end = candidate
            .char_indices()
            .take_while(|(_, character)| {
                character.is_ascii_alphanumeric() || matches!(character, '-' | '_')
            })
            .last()
            .map_or(0, |(index, character)| index + character.len_utf8());
        let name = &candidate[..name_end];
        let after = candidate[name_end..].trim_start();
        if !indented
            && name.starts_with(|character: char| character.is_ascii_alphabetic())
            && (name.contains('-') || is_sensitive_key(name))
            && after.starts_with(':')
        {
            result.push_str(name);
            result.push_str(": <redacted>");
            result.push_str(newline);
            continued_header = true;
        } else {
            result.push_str(line);
        }
    }
    result
}

fn is_clipboard_key(key: &str) -> bool {
    key.to_ascii_lowercase()
        .replace(['-', '_'], "")
        .contains("clipboard")
}

fn is_sensitive_key(key: &str) -> bool {
    let lower = key.to_ascii_lowercase();
    let compact = lower.replace(['-', '_'], "");
    [
        "token",
        "secret",
        "password",
        "passwd",
        "credential",
        "apikey",
        "accesskey",
        "privatekey",
        "auth",
        "cookie",
        "clipboard",
        "session",
        "pwd",
    ]
    .iter()
    .any(|needle| compact.contains(needle))
}

fn is_key_boundary(character: u8) -> bool {
    !(character.is_ascii_alphanumeric() || matches!(character, b'_' | b'-'))
}

fn balanced_sensitive_value_end(text: &str, start: usize) -> usize {
    let bytes = text.as_bytes();
    let mut closers = Vec::new();
    let mut quote = None;
    let mut escaped = false;
    let mut index = start;
    while index < bytes.len() {
        let byte = bytes[index];
        if let Some(active_quote) = quote {
            if byte == active_quote && !escaped {
                quote = None;
            }
            escaped = byte == b'\\' && !escaped;
            if byte != b'\\' {
                escaped = false;
            }
        } else {
            match byte {
                b'"' | b'\'' => quote = Some(byte),
                b'[' => closers.push(b']'),
                b'{' => closers.push(b'}'),
                b'(' => closers.push(b')'),
                b']' | b'}' | b')' if closers.last() == Some(&byte) => {
                    closers.pop();
                    if closers.is_empty() {
                        return index + 1;
                    }
                }
                _ => {}
            }
        }
        index += 1;
    }

    let mut end = start;
    while end < bytes.len() && !matches!(bytes[end], b'\r' | b'\n') {
        end += 1;
    }
    end
}

fn is_delimited_sensitive_key(key: &str) -> bool {
    let compact = key.to_ascii_lowercase().replace(['-', '_'], "");
    compact.contains("cookie") || compact.contains("auth")
}

fn delimited_sensitive_value_end(text: &str, start: usize) -> usize {
    let bytes = text.as_bytes();
    let mut quote = None;
    let mut escaped = false;
    let mut index = start;
    while index < bytes.len() {
        let byte = bytes[index];
        if let Some(active_quote) = quote {
            if byte == active_quote && !escaped {
                quote = None;
            }
            escaped = byte == b'\\' && !escaped;
            if byte != b'\\' {
                escaped = false;
            }
        } else {
            match byte {
                b'"' | b'\'' => quote = Some(byte),
                b'\r' | b'\n' | b',' | b'}' | b')' | b']' | b'&' => return index,
                _ => {}
            }
        }
        index += 1;
    }
    index
}

fn redact_assignments(text: &str) -> String {
    let bytes = text.as_bytes();
    let mut result = String::with_capacity(text.len());
    let mut copied = 0;
    let mut index = 0;
    while index < bytes.len() {
        if !text.is_char_boundary(index) {
            index += 1;
            continue;
        }
        let boundary = index == 0 || is_key_boundary(bytes[index - 1]);
        if !boundary {
            index += 1;
            continue;
        }
        let (key_end, after_key) = if matches!(bytes[index], b'"' | b'\'') {
            let quote = bytes[index];
            let Some(close) = text[index + 1..].find(quote as char) else {
                index += 1;
                continue;
            };
            let close = index + 1 + close;
            if !text[index + 1..close].chars().all(|character| {
                character.is_ascii_alphanumeric() || matches!(character, '_' | '-')
            }) {
                index += 1;
                continue;
            }
            (close + 1, close + 1)
        } else {
            let mut end = index;
            while end < bytes.len()
                && (bytes[end].is_ascii_alphanumeric() || matches!(bytes[end], b'_' | b'-'))
            {
                end += 1;
            }
            (end, end)
        };
        let key = if matches!(bytes[index], b'"' | b'\'') {
            &text[index + 1..key_end - 1]
        } else {
            &text[index..key_end]
        };
        let mut separator = after_key;
        while separator < bytes.len() && bytes[separator].is_ascii_whitespace() {
            separator += 1;
        }
        if key.is_empty()
            || !is_sensitive_key(key)
            || !matches!(bytes.get(separator), Some(b':' | b'='))
        {
            index = index.saturating_add(1);
            continue;
        }
        let mut value_start = separator + 1;
        while value_start < bytes.len() && bytes[value_start].is_ascii_whitespace() {
            value_start += 1;
        }
        let value_end = if matches!(bytes.get(value_start), Some(b'"' | b'\'')) {
            let quote = bytes[value_start];
            let mut end = value_start + 1;
            let mut escaped = false;
            while end < bytes.len() {
                let byte = bytes[end];
                if byte == quote && !escaped {
                    end += 1;
                    break;
                }
                escaped = byte == b'\\' && !escaped;
                if byte != b'\\' {
                    escaped = false;
                }
                end += 1;
            }
            end
        } else if matches!(bytes.get(value_start), Some(b'[' | b'{' | b'(')) {
            balanced_sensitive_value_end(text, value_start)
        } else if is_delimited_sensitive_key(key) {
            delimited_sensitive_value_end(text, value_start)
        } else if is_clipboard_key(key) {
            let mut end = value_start;
            while end < bytes.len() && !matches!(bytes[end], b'\r' | b'\n') {
                end += 1;
            }
            end
        } else {
            let mut end = value_start;
            while end < bytes.len()
                && !bytes[end].is_ascii_whitespace()
                && !matches!(bytes[end], b',' | b';' | b'}' | b')' | b']' | b'&')
            {
                end += 1;
            }
            end
        };
        result.push_str(&text[copied..index]);
        result.push_str(key);
        result.push_str("=<redacted>");
        copied = value_end;
        index = value_end;
    }
    result.push_str(&text[copied..]);
    result
}

fn redact_auth_schemes(text: &str) -> String {
    let result = redact_scheme(text, "Bearer", 0);
    redact_scheme(&result, "Basic", 0)
}

fn redact_scheme(text: &str, scheme: &str, mut search: usize) -> String {
    let mut result = String::with_capacity(text.len());
    let mut copied = 0;
    while let Some(found) = find_ascii_case_insensitive(text, scheme, search) {
        let boundary = found == 0 || is_key_boundary(text.as_bytes()[found - 1]);
        let after = found + scheme.len();
        if !boundary
            || !text
                .as_bytes()
                .get(after)
                .is_some_and(u8::is_ascii_whitespace)
        {
            search = after;
            continue;
        }
        let mut end = after;
        while end < text.len() && text.as_bytes()[end].is_ascii_whitespace() {
            end += 1;
        }
        let value_start = end;
        let value_end = if matches!(text.as_bytes().get(value_start), Some(b'"' | b'\'')) {
            let quote = text.as_bytes()[value_start];
            let mut end = value_start + 1;
            let mut escaped = false;
            while end < text.len() {
                let byte = text.as_bytes()[end];
                if byte == quote && !escaped {
                    end += 1;
                    break;
                }
                escaped = byte == b'\\' && !escaped;
                if byte != b'\\' {
                    escaped = false;
                }
                end += 1;
            }
            end
        } else {
            let mut end = value_start;
            while end < text.len()
                && !text.as_bytes()[end].is_ascii_whitespace()
                && !matches!(text.as_bytes()[end], b',' | b';' | b'"' | b'\'')
            {
                end += 1;
            }
            end
        };
        result.push_str(&text[copied..found]);
        result.push_str(scheme);
        result.push_str(" <redacted>");
        copied = value_end;
        search = copied;
    }
    result.push_str(&text[copied..]);
    result
}

fn has_url_scheme_immediately_before(text: &str, index: usize) -> bool {
    if index == 0 || text.as_bytes().get(index - 1) != Some(&b':') {
        return false;
    }
    let before_colon = &text[..index - 1];
    let start = before_colon
        .rfind(|character: char| {
            !(character.is_ascii_alphanumeric() || matches!(character, '+' | '-' | '.'))
        })
        .map_or(0, |offset| offset + 1);
    let scheme = &before_colon[start..];
    scheme.starts_with(|character: char| character.is_ascii_alphabetic())
        && scheme.chars().all(|character| {
            character.is_ascii_alphanumeric() || matches!(character, '+' | '-' | '.')
        })
}

fn is_path_start_boundary(text: &str, index: usize) -> bool {
    index == 0
        || text.as_bytes()[index - 1].is_ascii_whitespace()
        || matches!(
            text.as_bytes()[index - 1],
            b'=' | b':' | b'(' | b'[' | b'{' | b'"' | b'\''
        )
}

fn redact_path_tokens(text: &str) -> String {
    let bytes = text.as_bytes();
    let mut result = String::with_capacity(text.len());
    let mut copied = 0;
    let mut index = 0;
    while index + 1 < bytes.len() {
        if !text.is_char_boundary(index) {
            index += 1;
            continue;
        }
        let unc = matches!(bytes[index], b'\\' | b'/')
            && bytes[index + 1] == bytes[index]
            && is_path_start_boundary(text, index)
            && !has_url_scheme_immediately_before(text, index);
        let drive = bytes[index].is_ascii_alphabetic()
            && bytes[index + 1] == b':'
            && bytes
                .get(index + 2)
                .is_some_and(|byte| matches!(byte, b'/' | b'\\'))
            && is_path_start_boundary(text, index);
        let unix_user = index + 1 < bytes.len()
            && bytes[index] == b'/'
            && is_path_start_boundary(text, index)
            && (find_ascii_case_insensitive(&text[index..], "/home/", 0) == Some(0)
                || find_ascii_case_insensitive(&text[index..], "/users/", 0) == Some(0));
        if !(unc || drive || unix_user) {
            index += 1;
            continue;
        }
        let mut end = index;
        let mut parentheses = 0usize;
        while end < bytes.len() {
            let byte = bytes[end];
            if matches!(
                byte,
                b'\n' | b'\r' | b'"' | b'\'' | b'<' | b'>' | b',' | b';'
            ) {
                break;
            }
            match byte {
                b'(' => parentheses += 1,
                b')' if parentheses > 0 => parentheses -= 1,
                b')' | b']' | b'}' => break,
                b' ' | b'\t' => {
                    let mut next = end;
                    while next < bytes.len() && matches!(bytes[next], b' ' | b'\t') {
                        next += 1;
                    }
                    let mut token_end = next;
                    while token_end < bytes.len()
                        && !bytes[token_end].is_ascii_whitespace()
                        && !matches!(
                            bytes[token_end],
                            b'"' | b'\'' | b'<' | b'>' | b',' | b';' | b')' | b']' | b'}'
                        )
                    {
                        token_end += 1;
                    }
                    let token = &text[next..token_end];
                    let path_continues = bytes
                        .get(end - 1)
                        .is_some_and(|byte| matches!(byte, b'/' | b'\\'))
                        || token.contains(['/', '\\']);
                    if !path_continues && token.contains(['=', ':']) {
                        break;
                    }
                    end = next;
                    continue;
                }
                _ => {}
            }
            end += 1;
        }
        result.push_str(&text[copied..index]);
        result.push_str(if unc {
            "<network-path>"
        } else if unix_user {
            "<user-dir>"
        } else {
            "<path>"
        });
        copied = end;
        index = end;
    }
    result.push_str(&text[copied..]);
    result
}

fn snapshot_text(data_dir: &Path, snapshot: &Snapshot) -> String {
    let fields = [
        ("App version", &snapshot.app_version),
        ("OS", &snapshot.os),
        ("Architecture", &snapshot.architecture),
        ("Settings", &snapshot.settings),
        ("Updater intent", &snapshot.updater_intent),
        ("Updater phase", &snapshot.updater_phase),
        ("Updater status", &snapshot.updater_status),
        ("Updater tag", &snapshot.updater_tag),
        ("Last check", &snapshot.last_check),
        ("Pending MSI removals", &snapshot.pending_msi_removals),
    ];
    let mut metadata = String::from("Xinghe Launcher diagnostics\n");
    for (label, value) in fields {
        let value = redact(&sanitize_inline(value), data_dir);
        let value = truncate_utf8(&value, MAX_SNAPSHOT_FIELD_BYTES);
        metadata.push_str(label);
        metadata.push_str(": ");
        metadata.push_str(value);
        metadata.push('\n');
    }
    let metadata = truncate_utf8(&metadata, MAX_SNAPSHOT_METADATA_BYTES);
    let mut prefix = metadata.to_owned();
    if !prefix.ends_with('\n') {
        prefix.push('\n');
    }
    prefix.push_str("Log file: logs/launcher.log\n");
    prefix.push_str("Log tail:\n");

    let lines: Vec<_> = snapshot.log_tail.lines().collect();
    let start = lines.len().saturating_sub(MAX_LOG_TAIL_LINES);
    let mut selected_rev = Vec::new();
    let mut used = prefix.len();
    for line in lines[start..].iter().rev() {
        let line = redact(line, data_dir);
        let needed = line.len() + 1;
        if used + needed > MAX_SNAPSHOT_BYTES {
            break;
        }
        used += needed;
        selected_rev.push(line);
    }
    let has_selected_lines = !selected_rev.is_empty();
    prefix.push_str(
        &selected_rev
            .into_iter()
            .rev()
            .collect::<Vec<_>>()
            .join("\n"),
    );
    if has_selected_lines {
        prefix.push('\n');
    }
    prefix
}

/// Reads only the last 128 KiB of `launcher.log`, discards a seek-split first
/// line and returns at most 200 newest lines. Missing/unreadable logs yield an
/// empty tail so diagnostics export remains available.
pub(crate) fn read_log_tail(data_dir: &Path) -> String {
    let path = data_dir.join("logs/launcher.log");
    let Ok(mut file) = File::open(path) else {
        return String::new();
    };
    let Ok(length) = file.metadata().map(|metadata| metadata.len()) else {
        return String::new();
    };
    if length == 0 {
        return String::new();
    }
    let read_len = length.min(MAX_LOG_TAIL_BYTES as u64) as usize;
    let start = length - read_len as u64;
    if file.seek(SeekFrom::Start(start)).is_err() {
        return String::new();
    }
    let mut bytes = vec![0; read_len];
    if file.read_exact(&mut bytes).is_err() {
        return String::new();
    }
    let mut tail = String::from_utf8_lossy(&bytes).into_owned();
    if start > 0 {
        let Some(newline) = tail.find('\n') else {
            return String::new();
        };
        tail.drain(..=newline);
    }
    let lines: Vec<_> = tail.lines().collect();
    let first = lines.len().saturating_sub(MAX_LOG_TAIL_LINES);
    let mut result = lines[first..].join("\n");
    if !result.is_empty() {
        result.push('\n');
    }
    result
}

fn final_snapshot_text(text: &str, data_dir: &Path) -> String {
    let mut result = redact(text, data_dir);
    if result.len() > MAX_SNAPSHOT_BYTES || !result.ends_with('\n') {
        let limit = MAX_SNAPSHOT_BYTES.saturating_sub(1);
        let mut end = truncate_utf8(&result, limit).len();
        if let Some(newline) = result[..end].rfind('\n') {
            end = newline + 1;
        }
        result.truncate(end);
        if !result.ends_with('\n') {
            result.push('\n');
        }
    }
    result
}

/// Formats only the supplied `Snapshot`, redacts it again and saves one bounded
/// `diagnostics-<UTC>.txt` file, retaining the three newest by filename.
pub fn write_snapshot(data_dir: &Path, snapshot: &Snapshot) -> Result<PathBuf, String> {
    let text = snapshot_text(data_dir, snapshot);
    let timestamp = Utc::now().format("%Y%m%dT%H%M%SZ").to_string();
    save_snapshot_text_at(data_dir, &text, &timestamp)
}

fn next_snapshot_suffix(directory: &Path, timestamp: &str) -> u64 {
    let prefix = format!("diagnostics-{timestamp}");
    let collision_prefix = format!("{prefix}-");
    let mut next = 0u64;
    if let Ok(entries) = fs::read_dir(directory) {
        for entry in entries.flatten() {
            let name = entry.file_name();
            let Some(name) = name.to_str() else {
                continue;
            };
            let Some(stem) = name.strip_suffix(".txt") else {
                continue;
            };
            if stem == prefix {
                next = next.max(1);
            } else if let Some(suffix) = stem.strip_prefix(&collision_prefix)
                && !suffix.is_empty()
                && suffix.bytes().all(|byte| byte.is_ascii_digit())
                && let Ok(suffix) = suffix.parse::<u64>()
            {
                next = next.max(suffix.saturating_add(1));
            }
        }
    }
    next
}

fn save_snapshot_text_at(data_dir: &Path, text: &str, timestamp: &str) -> Result<PathBuf, String> {
    let path = write_snapshot_file_at(data_dir, text, timestamp)?;
    retain_snapshots(&data_dir.join("diagnostics"), data_dir)?;
    Ok(path)
}

fn write_snapshot_file_at(data_dir: &Path, text: &str, timestamp: &str) -> Result<PathBuf, String> {
    let text = final_snapshot_text(text, data_dir);
    let directory = data_dir.join("diagnostics");
    fs::create_dir_all(&directory).map_err(|error| {
        redact(
            &format!("snapshot directory creation failed: {error}"),
            data_dir,
        )
    })?;
    let mut suffix = next_snapshot_suffix(&directory, timestamp);
    let (path, mut file) = loop {
        let name = if suffix == 0 {
            format!("diagnostics-{timestamp}.txt")
        } else {
            format!("diagnostics-{timestamp}-{suffix}.txt")
        };
        let path = directory.join(name);
        match OpenOptions::new().create_new(true).write(true).open(&path) {
            Ok(file) => break (path, file),
            Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => {
                suffix = suffix
                    .checked_add(1)
                    .ok_or_else(|| "snapshot filename suffix exhausted".to_owned())?;
            }
            Err(error) => {
                return Err(redact(
                    &format!("snapshot file creation failed: {error}"),
                    data_dir,
                ));
            }
        }
    };
    if let Err(error) = <File as Write>::write_all(&mut file, text.as_bytes()) {
        let _ = fs::remove_file(&path);
        return Err(redact(
            &format!("snapshot file write failed: {error}"),
            data_dir,
        ));
    }
    drop(file);
    Ok(path)
}

fn snapshot_sort_key(path: &Path) -> (String, u64) {
    let name = path
        .file_name()
        .and_then(|name| name.to_str())
        .unwrap_or("");
    let stem = name.strip_suffix(".txt").unwrap_or(name);
    if let Some((timestamp, suffix)) = stem.rsplit_once('-')
        && !suffix.is_empty()
        && suffix.bytes().all(|byte| byte.is_ascii_digit())
    {
        return (timestamp.to_owned(), suffix.parse().unwrap_or(u64::MAX));
    }
    (stem.to_owned(), 0)
}

fn retain_snapshots(directory: &Path, data_dir: &Path) -> Result<(), String> {
    let mut files = Vec::new();
    let entries = fs::read_dir(directory).map_err(|error| {
        redact(
            &format!("snapshot retention listing failed: {error}"),
            data_dir,
        )
    })?;
    for entry in entries {
        let entry = entry.map_err(|error| {
            redact(
                &format!("snapshot retention entry failed: {error}"),
                data_dir,
            )
        })?;
        let name = entry.file_name();
        let Some(name) = name.to_str() else {
            continue;
        };
        if name.starts_with("diagnostics-")
            && name.ends_with(".txt")
            && entry.file_type().is_ok_and(|kind| kind.is_file())
        {
            files.push(entry.path());
        }
    }
    files.sort_by_cached_key(|path| snapshot_sort_key(path));
    if files.len() > 3 {
        for path in &files[..files.len() - 3] {
            fs::remove_file(path).map_err(|error| {
                redact(
                    &format!("snapshot retention removal failed: {error}"),
                    data_dir,
                )
            })?;
        }
    }
    Ok(())
}

trait ClipboardSink {
    fn set_text(&mut self, text: &str) -> Result<(), String>;
}

// Task 7 wires this module only for tests; Task 8 calls the production wrapper.
#[allow(dead_code)]
struct SystemClipboard;

impl ClipboardSink for SystemClipboard {
    fn set_text(&mut self, text: &str) -> Result<(), String> {
        let mut clipboard = Clipboard::new().map_err(|error| error.to_string())?;
        clipboard.set_text(text).map_err(|error| error.to_string())
    }
}

/// Saves and copies a diagnostics snapshot. A save failure never suppresses the
/// clipboard attempt, and a clipboard failure is always included in `error`.
#[allow(dead_code)] // Task 8 replaces the test-only module declaration and calls this.
pub fn export_snapshot(data_dir: &Path, snapshot: &Snapshot) -> ExportResult {
    let mut clipboard = SystemClipboard;
    export_with(data_dir, snapshot, &mut clipboard)
}

fn export_with(
    data_dir: &Path,
    snapshot: &Snapshot,
    clipboard: &mut dyn ClipboardSink,
) -> ExportResult {
    let text = snapshot_text(data_dir, snapshot);
    let timestamp = Utc::now().format("%Y%m%dT%H%M%SZ").to_string();
    let mut result = ExportResult::default();
    let mut errors = Vec::new();
    match write_snapshot_file_at(data_dir, &text, &timestamp) {
        Ok(path) => {
            result.snapshot_path = Some(path);
            if let Err(error) = retain_snapshots(&data_dir.join("diagnostics"), data_dir) {
                errors.push(format!("snapshot retention failed: {error}"));
            }
        }
        Err(error) => errors.push(format!("save failed: {error}")),
    }
    let copied_text = final_snapshot_text(&text, data_dir);
    match clipboard.set_text(&copied_text) {
        Ok(()) => result.copied = true,
        Err(error) => errors.push(format!("clipboard failed: {}", redact(&error, data_dir))),
    }
    if !errors.is_empty() {
        result.error = Some(redact(&errors.join("; "), data_dir));
    }
    result
}

#[cfg(test)]
mod tests {
    use super::*;
    use log::{Level, info};
    use std::fs::File;
    use std::path::{Path, PathBuf};
    use std::process::Command;
    use std::sync::Arc;
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::sync::mpsc;
    use std::time::Duration;

    const CHILD_MARKER: &str = "XINGHE_DIAGNOSTICS_CHILD_TEST";
    const CHILD_DATA_DIR: &str = "XINGHE_DIAGNOSTICS_CHILD_DATA_DIR";

    fn fixture_snapshot() -> Snapshot {
        Snapshot {
            app_version: "0.13.8".into(),
            os: "Windows 11".into(),
            architecture: "x86_64".into(),
            settings: "theme=dark; language=en".into(),
            updater_intent: "Upgrade".into(),
            updater_phase: "Idle".into(),
            updater_status: "No update in progress".into(),
            updater_tag: "v0.13.8".into(),
            last_check: "2026-11-30T12:00:00Z".into(),
            pending_msi_removals: "1 (example-app)".into(),
            log_tail: String::new(),
        }
    }

    fn log_files(dir: &Path) -> Vec<PathBuf> {
        let mut files: Vec<_> = std::fs::read_dir(dir)
            .unwrap()
            .map(|entry| entry.unwrap().path())
            .filter(|path| path.is_file())
            .collect();
        files.sort();
        files
    }

    fn snapshot_files(dir: &Path) -> Vec<PathBuf> {
        let mut files: Vec<_> = std::fs::read_dir(dir.join("diagnostics"))
            .unwrap()
            .map(|entry| entry.unwrap().path())
            .filter(|path| {
                path.is_file()
                    && path
                        .file_name()
                        .and_then(|name| name.to_str())
                        .is_some_and(|name| {
                            name.starts_with("diagnostics-") && name.ends_with(".txt")
                        })
            })
            .collect();
        files.sort();
        files
    }

    fn file_name(path: &Path) -> String {
        path.file_name().unwrap().to_string_lossy().into_owned()
    }

    fn child_output(test_name: &str, data_dir: &Path) -> std::process::Output {
        Command::new(std::env::current_exe().unwrap())
            .args(["--exact", test_name, "--nocapture"])
            .env(CHILD_MARKER, "1")
            .env(CHILD_DATA_DIR, data_dir)
            .output()
            .unwrap()
    }

    fn assert_child_success(output: &std::process::Output) {
        assert!(
            output.status.success(),
            "child failed\nstdout:\n{}\nstderr:\n{}",
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
        );
    }

    #[derive(Default)]
    struct FakeClipboard {
        text: Option<String>,
        fail: bool,
    }

    impl ClipboardSink for FakeClipboard {
        fn set_text(&mut self, text: &str) -> Result<(), String> {
            if self.fail {
                Err("clipboard unavailable token=clipboard-secret".into())
            } else {
                self.text = Some(text.to_owned());
                Ok(())
            }
        }
    }

    #[test]
    fn fix1_f7_redacts_generic_windows_and_unc_paths_completely() {
        for (input, expected) in [
            (
                "install:C:\\Users\\Bob\\private\nnext=ok",
                "install:<path>\nnext=ok",
            ),
            ("//server/share/private\nnext=ok", "<network-path>\nnext=ok"),
            (
                "D:\\Apps\\Xinghe Launcher\\app.exe\nnext=ok",
                "<path>\nnext=ok",
            ),
        ] {
            let redacted = redact(input, Path::new("C:/data"));
            assert_eq!(redacted, expected);
        }
    }

    #[test]
    fn fix1_f6_redacts_known_root_with_mixed_separators_and_unicode_case() {
        let data = Path::new(r"D:\Foo Bar\Jörg");
        for (input, expected) in [
            (
                r"path=D:/Foo Bar\Jörg/state.json",
                "path=<data-dir>/state.json",
            ),
            (
                r"path=d:\FOO BAR\JÖRG\state.json",
                r"path=<data-dir>\state.json",
            ),
        ] {
            let redacted = redact(input, data);
            assert_eq!(redacted, expected);
        }
    }

    #[test]
    fn fix1_f5_redacts_non_http_url_secrets() {
        for (input, base) in [
            (
                "ftp://alice:secret@example.com/file?q=private#fragment",
                "ftp://example.com/file",
            ),
            (
                "ws://bob:credential@example.com/socket?value=hidden#frag",
                "ws://example.com/socket",
            ),
            (
                "WSS://carol:pass@example.com/stream?q=uppercase#tail",
                "WSS://example.com/stream",
            ),
            (
                "FTP://dave:password@example.com/download?name=confidential#end",
                "FTP://example.com/download",
            ),
        ] {
            let redacted = redact(input, Path::new("C:/data"));
            assert!(redacted.contains(base), "lost base URL: {redacted}");
            for secret in [
                "alice",
                "bob",
                "carol",
                "dave",
                "secret",
                "credential",
                "pass",
                "password",
                "private",
                "hidden",
                "uppercase",
                "confidential",
                "fragment",
                "frag",
                "tail",
                "end",
            ] {
                assert!(!redacted.contains(secret), "leaked {secret}: {redacted}");
            }
        }
    }

    #[test]
    fn fix1_f4_redacts_folded_no_hyphen_sensitive_headers() {
        for newline in ["\n", "\r\n"] {
            for header in ["Token", "APIKey", "Authentication"] {
                for folded in [
                    " folded-one-secret".to_string(),
                    format!(" folded-one-secret{newline} folded-two-secret"),
                ] {
                    let input =
                        format!("{header}: header-secret{newline}{folded}{newline}Next: keep");
                    let redacted = redact(&input, Path::new("C:/data"));
                    for secret in ["header-secret", "folded-one-secret", "folded-two-secret"] {
                        assert!(!redacted.contains(secret), "leaked {secret}: {redacted}");
                    }
                    assert!(
                        redacted.contains("Next: keep"),
                        "lost following header: {redacted}"
                    );
                }
            }
        }
    }

    #[test]
    fn fix1_f3_redacts_complete_structured_sensitive_values() {
        for (input, following) in [
            (r#"tokens=["abc","def"],"next":"ok""#, r#""next":"ok""#),
            (
                r#"token={"alg":"HS256","signature":"abc"},"next":"ok""#,
                r#""next":"ok""#,
            ),
            ("cookie=first=abc;opaque=def\nnext=ok", "next=ok"),
        ] {
            let redacted = redact(input, Path::new("C:/data"));
            for secret in ["abc", "def", "HS256", "opaque"] {
                assert!(!redacted.contains(secret), "leaked {secret}: {redacted}");
            }
            assert!(
                redacted.contains(following),
                "lost unrelated field: {redacted}"
            );
        }
    }

    #[test]
    fn fix1_f2_redacts_complete_auth_credentials() {
        for input in [
            "auth=Bearer abc",
            "Authentication: Bearer abc",
            "Basic \"abc\"",
            "auth=Basic \"abc\"",
        ] {
            let redacted = redact(input, Path::new("C:/data"));
            assert!(!redacted.contains("abc"), "leaked credential: {redacted}");
            assert!(
                !redacted.contains('"'),
                "leaked quoted credential: {redacted}"
            );
            assert!(
                redacted.contains("<redacted>"),
                "missing redaction: {redacted}"
            );
        }
    }

    #[test]
    fn fix1_f1_redacts_multiword_clipboard_labels() {
        for input in [
            "Clipboard: hello private world\nnext=ok",
            "clipboard=hello private world",
            "clipboard_text=hello private world",
            "Clipboard data: hello private world\nnext=ok",
        ] {
            let redacted = redact(input, Path::new("C:/data"));
            for secret in ["hello", "private", "world"] {
                assert!(!redacted.contains(secret), "leaked {secret}: {redacted}");
            }
            if input.contains("next=ok") {
                assert!(redacted.contains("next=ok"), "lost next record: {redacted}");
            }
        }
    }

    #[test]
    fn fix1_f1_export_redacts_multiword_clipboard_labels() {
        let dir = tempfile::tempdir().unwrap();
        let mut snapshot = fixture_snapshot();
        snapshot.log_tail = concat!(
            "Clipboard: hello private world\n",
            "next=ok\n",
            "clipboard=hello private world\n",
            "clipboard_text=hello private world\n",
            "Clipboard data: hello private world\n",
            "next=ok\n",
        )
        .into();
        let mut clipboard = FakeClipboard::default();
        let result = export_with(dir.path(), &snapshot, &mut clipboard);
        assert!(result.copied);
        let copied = clipboard.text.unwrap();
        for secret in ["hello", "private", "world"] {
            assert!(!copied.contains(secret), "leaked {secret}: {copied}");
        }
        assert_eq!(copied.matches("next=ok").count(), 2);
        let saved = std::fs::read_to_string(result.snapshot_path.unwrap()).unwrap();
        assert_eq!(saved, copied);
    }

    struct PartialWriteWriter {
        file: File,
        fail_next_write: bool,
        metadata_failure: Arc<AtomicBool>,
    }

    impl PartialWriteWriter {
        fn new(path: &Path, metadata_failure: Arc<AtomicBool>) -> Self {
            let file = OpenOptions::new()
                .read(true)
                .append(true)
                .open(path)
                .unwrap();
            Self {
                file,
                fail_next_write: true,
                metadata_failure,
            }
        }
    }

    impl LogWriter for PartialWriteWriter {
        fn write_all(&mut self, bytes: &[u8]) -> io::Result<()> {
            if self.fail_next_write {
                self.fail_next_write = false;
                let prefix = bytes.len().min(12);
                <File as Write>::write_all(&mut self.file, &bytes[..prefix])?;
                return Err(io::Error::other("injected partial write"));
            }
            <File as Write>::write_all(&mut self.file, bytes)
        }

        fn metadata(&self) -> io::Result<fs::Metadata> {
            if self.metadata_failure.load(Ordering::Relaxed) {
                Err(io::Error::other("injected metadata failure"))
            } else {
                File::metadata(&self.file)
            }
        }

        fn flush(&mut self) -> io::Result<()> {
            <File as Write>::flush(&mut self.file)
        }
    }

    #[test]
    fn rolling_log_keeps_only_three_bounded_files() {
        let dir = tempfile::tempdir().unwrap();
        let mut log = RollingLog::new(dir.path(), 512).unwrap();
        for i in 0..20 {
            log.append(&format!("line {i} {}", "x".repeat(80))).unwrap();
        }
        let files = log_files(dir.path());
        assert_eq!(files.len(), 3);
        for file in files {
            assert!(std::fs::metadata(file).unwrap().len() <= 512);
        }
    }

    #[test]
    fn rolling_log_rotates_before_overflow_and_preserves_newest_order() {
        let dir = tempfile::tempdir().unwrap();
        let mut log = RollingLog::new(dir.path(), 512).unwrap();
        log.append(&format!("{}\n", "a".repeat(510))).unwrap();
        log.append("newest\n").unwrap();

        let current = std::fs::read(dir.path().join("launcher.log")).unwrap();
        let first = std::fs::read(dir.path().join("launcher.log.1")).unwrap();
        assert_eq!(current, b"newest\n");
        assert_eq!(first.len(), 511);
        assert!(first.starts_with(b"a"));
        assert_eq!(log.state.current_bytes, 7);
    }

    #[test]
    fn rolling_log_rotation_failure_retains_current_file_and_status() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::create_dir(dir.path().join("launcher.log.2")).unwrap();
        let mut log = RollingLog::new(dir.path(), 512).unwrap();
        log.append("before\n").unwrap();
        let before = std::fs::read(dir.path().join("launcher.log")).unwrap();

        let error = log.append(&format!("{}\n", "x".repeat(600))).unwrap_err();
        assert!(error.contains("rotate"));
        assert_eq!(
            std::fs::read(dir.path().join("launcher.log")).unwrap(),
            before
        );
        assert_eq!(log.state.current_bytes, 7);
        assert!(
            log.state
                .last_error
                .as_deref()
                .is_some_and(|error| { error.contains("rotate") && !error.contains("Alice") })
        );
    }

    #[test]
    fn fix1_f12_partial_write_error_reconciles_before_later_appends() {
        let dir = tempfile::tempdir().unwrap();
        let mut log = RollingLog::new(dir.path(), 512).unwrap();
        log.append(&format!("{}\n", "a".repeat(479))).unwrap();
        log.state.file = Box::new(PartialWriteWriter::new(
            &dir.path().join("launcher.log"),
            Arc::new(AtomicBool::new(false)),
        ));

        let error = log.append(&format!("{}\n", "b".repeat(19))).unwrap_err();
        assert!(
            error.contains("injected partial write"),
            "wrong error: {error}"
        );
        for index in 0..70 {
            log.append(&format!("entry-{index:02}\n")).unwrap();
            for path in log_files(dir.path()) {
                let size = std::fs::metadata(path).unwrap().len();
                assert!(size <= 512, "rolling file exceeded bound: {size}");
            }
        }
        let files = log_files(dir.path());
        assert_eq!(files.len(), 3);
        assert!(dir.path().join("launcher.log.1").exists());
    }

    #[test]
    fn fix1_f12_unknown_size_blocks_writes_until_reconciliation() {
        let dir = tempfile::tempdir().unwrap();
        let mut log = RollingLog::new(dir.path(), 512).unwrap();
        log.append(&format!("{}\n", "a".repeat(479))).unwrap();
        let metadata_failure = Arc::new(AtomicBool::new(true));
        log.state.file = Box::new(PartialWriteWriter::new(
            &dir.path().join("launcher.log"),
            Arc::clone(&metadata_failure),
        ));

        assert!(log.append(&format!("{}\n", "b".repeat(19))).is_err());
        let before = std::fs::read(dir.path().join("launcher.log")).unwrap();
        let error = log.append("blocked\n").unwrap_err();
        assert!(
            error.contains("reconcil"),
            "write continued without a known size: {error}"
        );
        assert_eq!(
            std::fs::read(dir.path().join("launcher.log")).unwrap(),
            before
        );

        metadata_failure.store(false, Ordering::Relaxed);
        log.append("after-reconciliation\n").unwrap();
        assert!(
            std::fs::read_to_string(dir.path().join("launcher.log"))
                .unwrap()
                .contains("after-reconciliation")
        );
        for path in log_files(dir.path()) {
            assert!(std::fs::metadata(path).unwrap().len() <= 512);
        }
    }

    #[test]
    fn rolling_log_write_failure_retains_current_file_and_status() {
        let dir = tempfile::tempdir().unwrap();
        let mut log = RollingLog::new(dir.path(), 512).unwrap();
        log.append("before\n").unwrap();
        log.state.file = Box::new(File::open(dir.path().join("launcher.log")).unwrap());

        assert!(log.append("cannot write\n").is_err());
        assert_eq!(log.state.current_bytes, 7);
        assert_eq!(
            std::fs::read_to_string(dir.path().join("launcher.log")).unwrap(),
            "before\n"
        );
        assert!(log.state.last_error.is_some());
    }

    #[test]
    fn formatted_log_lines_are_bounded_and_utf8_safe() {
        let line = format_log_line(Level::Info, "updater", &"é".repeat(10_000));
        assert!(line.len() <= 4096);
        assert!(line.ends_with('\n'));
        assert!(std::str::from_utf8(line.as_bytes()).is_ok());
        assert_eq!(line.matches('\n').count(), 1);
    }

    #[test]
    fn formatted_log_lines_flatten_control_characters() {
        let line = format_log_line(Level::Error, "test", "first\nsecond\rthird\tlast");
        assert_eq!(line.matches('\n').count(), 1);
        assert!(line.contains("first\\nsecond\\rthird\\tlast"));
    }

    #[test]
    fn redaction_removes_real_paths_url_secrets_and_clipboard_like_values() {
        let data = Path::new("C:/Users/Alice/AppData/Local/Xinghe Launcher");
        let text = "path=C:/Users/Alice/AppData/Local/Xinghe Launcher/state.json https://api.github.com/x?token=secret Authorization: Bearer abc clipboard=hello";
        let redacted = redact(text, data);
        assert!(!redacted.contains("Alice"));
        assert!(!redacted.contains("secret"));
        assert!(!redacted.contains("Bearer abc"));
        assert!(!redacted.contains("clipboard=hello"));
        assert!(redacted.contains("https://api.github.com/x"));
    }

    #[test]
    fn redaction_handles_case_slashes_user_install_and_unc_paths() {
        let data = Path::new(r"C:\Users\Alice\AppData\Local\Xinghe Launcher");
        let text = concat!(
            "c:/users/alice/appdata/local/xinghe launcher/state.json ",
            r"C:\Users\Bob\private ",
            r"C:\Program Files\Xinghe Launcher\app.exe ",
            r"\\server\share\private"
        );
        let redacted = redact(text, data);
        for secret in [
            "Alice",
            "alice",
            "Bob",
            "Program Files",
            "server",
            "private",
        ] {
            assert!(!redacted.contains(secret), "leaked {secret}: {redacted}");
        }
    }

    #[test]
    fn redaction_removes_url_userinfo_query_and_fragment() {
        let text =
            "https://account:password@example.com/download?access_token=abc#private-fragment";
        let redacted = redact(text, Path::new("C:/data"));
        assert!(redacted.contains("https://example.com/download"));
        for secret in ["account", "password", "abc", "private-fragment"] {
            assert!(!redacted.contains(secret), "leaked {secret}: {redacted}");
        }
    }

    #[test]
    fn redaction_removes_headers_cookies_tokens_passwords_and_clipboard() {
        let text = concat!(
            "Authorization: Bearer header-secret\n",
            "Proxy-Authorization: Basic proxy-secret\n",
            "Cookie: session=cookie-secret\n",
            "Set-Cookie: auth=other-secret\n",
            "X-Api-Key: api-secret\n",
            r#"{"password":"json-secret","access_token":"token-secret"}"#,
            "\nclipboard=\"private clipboard text\""
        );
        let redacted = redact(text, Path::new("C:/data"));
        for secret in [
            "header-secret",
            "proxy-secret",
            "cookie-secret",
            "other-secret",
            "api-secret",
            "json-secret",
            "token-secret",
            "private clipboard text",
        ] {
            assert!(!redacted.contains(secret), "leaked {secret}: {redacted}");
        }
    }

    #[test]
    fn redaction_removes_folded_headers_and_labeled_clipboard_contents() {
        let text = concat!(
            "Authorization: Bearer header-secret\n",
            " folded-header-secret\n",
            "X-Custom-Header: custom-header-secret\n",
            "clipboard contents: private-clipboard-secret"
        );
        let redacted = redact(text, Path::new("C:/data"));
        for secret in [
            "header-secret",
            "folded-header-secret",
            "custom-header-secret",
            "private-clipboard-secret",
        ] {
            assert!(!redacted.contains(secret), "leaked {secret}: {redacted}");
        }
    }

    #[test]
    fn redaction_handles_unicode_around_sensitive_values() {
        let text = "é token=秘密🔒 clipboard=内容🚀 path=C:\\Users\\Zoë\\private";
        let redacted = redact(text, Path::new("C:/data"));
        for secret in ["秘密", "内容", "Zoë", "private"] {
            assert!(!redacted.contains(secret), "leaked {secret}: {redacted}");
        }
        assert!(redacted.contains("é"));
    }

    #[test]
    fn redaction_is_idempotent() {
        let data = Path::new("C:/Users/Alice/AppData/Local/Xinghe Launcher");
        let text = "path=C:/Users/Alice/state.json token=abc https://example.com/x?q=secret";
        let once = redact(text, data);
        let twice = redact(&once, data);
        assert_eq!(once, twice);
    }

    #[test]
    fn fix1_f8_snapshot_names_relative_log_file() {
        let dir = tempfile::tempdir().unwrap();
        let path = write_snapshot(dir.path(), &fixture_snapshot()).unwrap();
        let text = std::fs::read_to_string(path).unwrap();
        assert_eq!(text.matches("Log file: logs/launcher.log").count(), 1);
        let log_file = text.find("Log file: logs/launcher.log").unwrap();
        let log_tail = text.find("Log tail:\n").unwrap();
        assert!(log_file < log_tail);
        assert!(!text.contains(&dir.path().display().to_string()));
        assert!(text.len() <= MAX_SNAPSHOT_BYTES);
    }

    #[test]
    fn snapshot_keeps_only_200_complete_short_log_lines() {
        let dir = tempfile::tempdir().unwrap();
        let mut snapshot = fixture_snapshot();
        snapshot.log_tail = (0..300)
            .map(|index| format!("entry-{index:03}\n"))
            .collect();
        let path = write_snapshot(dir.path(), &snapshot).unwrap();
        let text = std::fs::read_to_string(path).unwrap();
        let (_, tail) = text.split_once("Log tail:\n").unwrap();
        let lines: Vec<_> = tail.lines().collect();
        assert_eq!(lines.len(), 200);
        assert_eq!(lines.first(), Some(&"entry-100"));
        assert_eq!(lines.last(), Some(&"entry-299"));
        assert!(tail.ends_with('\n'));
    }

    #[test]
    fn snapshot_is_bounded_for_oversized_fields_and_tail() {
        let dir = tempfile::tempdir().unwrap();
        let mut snapshot = fixture_snapshot();
        snapshot.settings = "é".repeat(100_000);
        snapshot.log_tail = (0..300)
            .map(|index| format!("entry-{index:03}-{}\n", "x".repeat(1000)))
            .collect();
        let path = write_snapshot(dir.path(), &snapshot).unwrap();
        let bytes = std::fs::read(path).unwrap();
        assert!(bytes.len() <= 128 * 1024);
        let text = String::from_utf8(bytes).unwrap();
        let (_, tail) = text.split_once("Log tail:\n").unwrap();
        assert!(tail.lines().count() <= 200);
        assert!(tail.lines().all(|line| line.starts_with("entry-")));
        assert!(tail.ends_with('\n'));
    }

    #[test]
    fn bounded_log_tail_discards_seek_partial_line_and_keeps_newest_200() {
        let dir = tempfile::tempdir().unwrap();
        let logs = dir.path().join("logs");
        std::fs::create_dir(&logs).unwrap();
        let mut contents = "X".repeat(128 * 1024 + 10);
        contents.push('\n');
        for index in 0..250 {
            contents.push_str(&format!("complete-{index:03}\n"));
        }
        std::fs::write(logs.join("launcher.log"), contents).unwrap();

        let tail = read_log_tail(dir.path());
        assert!(tail.len() <= 128 * 1024);
        assert!(!tail.contains('X'));
        let lines: Vec<_> = tail.lines().collect();
        assert_eq!(lines.len(), 200);
        assert_eq!(lines.first(), Some(&"complete-050"));
        assert_eq!(lines.last(), Some(&"complete-249"));
    }

    #[test]
    fn snapshot_does_not_ingest_state_or_environment() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(
            dir.path().join("state.json"),
            r#"{"private_state_marker":"full-state-secret"}"#,
        )
        .unwrap();
        let environment_marker = std::env::var("PATH").unwrap_or_default();
        let path = write_snapshot(dir.path(), &fixture_snapshot()).unwrap();
        let text = std::fs::read_to_string(path).unwrap();
        assert!(!text.contains("full-state-secret"));
        assert!(!text.contains("private_state_marker"));
        assert!(!text.contains(&environment_marker));
        assert!(text.contains("0.13.8"));
        assert!(text.contains("Windows 11"));
    }

    #[test]
    fn snapshot_redacts_supplied_fields_and_log_tail_before_save() {
        let dir = tempfile::tempdir().unwrap();
        let data = dir.path().join("Users/Alice/AppData/Local/Xinghe Launcher");
        let mut snapshot = fixture_snapshot();
        snapshot.settings = format!(
            "path={} token=snapshot-secret https://example.com/x?q=url-secret",
            data.display()
        );
        snapshot.updater_status = "Authorization: Bearer status-secret".into();
        snapshot.log_tail = "clipboard=clipboard-secret\n".into();
        let path = write_snapshot(&data, &snapshot).unwrap();
        let text = std::fs::read_to_string(path).unwrap();
        for secret in [
            "Alice",
            "snapshot-secret",
            "url-secret",
            "status-secret",
            "clipboard-secret",
        ] {
            assert!(!text.contains(secret), "leaked {secret}: {text}");
        }
    }

    #[test]
    fn snapshot_collision_names_are_windows_safe() {
        let dir = tempfile::tempdir().unwrap();
        let timestamp = "20261130T123456Z";
        let first = save_snapshot_text_at(dir.path(), "first", timestamp).unwrap();
        let second = save_snapshot_text_at(dir.path(), "second", timestamp).unwrap();
        let third = save_snapshot_text_at(dir.path(), "third", timestamp).unwrap();
        assert_eq!(file_name(&first), "diagnostics-20261130T123456Z.txt");
        assert_eq!(file_name(&second), "diagnostics-20261130T123456Z-1.txt");
        assert_eq!(file_name(&third), "diagnostics-20261130T123456Z-2.txt");
        for path in [first, second, third] {
            let name = file_name(&path);
            assert!(
                name.chars()
                    .all(|character| character.is_ascii_alphanumeric() || "-.".contains(character))
            );
        }
    }

    #[test]
    fn snapshot_retention_keeps_three_newest_by_filename() {
        let dir = tempfile::tempdir().unwrap();
        for timestamp in [
            "20261130T120000Z",
            "20261130T120001Z",
            "20261130T120002Z",
            "20261130T120003Z",
        ] {
            save_snapshot_text_at(dir.path(), "snapshot", timestamp).unwrap();
        }
        std::fs::write(dir.path().join("diagnostics/notes.txt"), "keep").unwrap();
        let names: Vec<_> = snapshot_files(dir.path())
            .iter()
            .map(|path| file_name(path))
            .collect();
        assert_eq!(
            names,
            [
                "diagnostics-20261130T120001Z.txt",
                "diagnostics-20261130T120002Z.txt",
                "diagnostics-20261130T120003Z.txt",
            ]
        );
        assert_eq!(
            std::fs::read_to_string(dir.path().join("diagnostics/notes.txt")).unwrap(),
            "keep"
        );
    }

    #[test]
    fn snapshot_retention_orders_numeric_collision_suffixes() {
        let dir = tempfile::tempdir().unwrap();
        let mut newest = None;
        for _ in 0..14 {
            newest =
                Some(save_snapshot_text_at(dir.path(), "snapshot", "20261130T123456Z").unwrap());
        }
        assert!(newest.as_ref().is_some_and(|path| path.exists()));
        let names: Vec<_> = snapshot_files(dir.path())
            .iter()
            .map(|path| file_name(path))
            .collect();
        assert_eq!(
            names,
            [
                "diagnostics-20261130T123456Z-11.txt",
                "diagnostics-20261130T123456Z-12.txt",
                "diagnostics-20261130T123456Z-13.txt",
            ]
        );
    }

    #[cfg(windows)]
    #[test]
    fn fix1_f11_export_keeps_saved_path_when_retention_fails() {
        use std::os::windows::fs::OpenOptionsExt;

        let dir = tempfile::tempdir().unwrap();
        for timestamp in ["20000101T000000Z", "20000101T000001Z", "20000101T000002Z"] {
            save_snapshot_text_at(dir.path(), "snapshot", timestamp).unwrap();
        }
        let oldest = dir
            .path()
            .join("diagnostics/diagnostics-20000101T000000Z.txt");
        let locked = OpenOptions::new()
            .read(true)
            // FILE_SHARE_READ | FILE_SHARE_WRITE, deliberately excluding FILE_SHARE_DELETE.
            .share_mode(0x1 | 0x2)
            .open(&oldest)
            .unwrap();
        let mut clipboard = FakeClipboard::default();
        let result = export_with(dir.path(), &fixture_snapshot(), &mut clipboard);
        assert!(
            result.snapshot_path.is_some(),
            "lost saved path after retention failure: {result:?}"
        );
        assert!(result.snapshot_path.as_ref().unwrap().exists());
        assert!(result.copied);
        assert!(clipboard.text.is_some());
        let error = result.error.as_deref().expect("missing retention error");
        assert!(error.contains("retention"), "wrong error: {error}");
        assert!(!error.contains("save failed"), "mislabeled save: {error}");
        assert_eq!(snapshot_files(dir.path()).len(), 4);
        drop(locked);
    }

    #[test]
    fn export_save_failure_still_attempts_clipboard() {
        let dir = tempfile::tempdir().unwrap();
        let not_a_directory = dir.path().join("not-a-directory");
        std::fs::write(&not_a_directory, "file").unwrap();
        let mut clipboard = FakeClipboard::default();
        let result = export_with(&not_a_directory, &fixture_snapshot(), &mut clipboard);
        assert!(result.snapshot_path.is_none());
        assert!(result.copied);
        assert!(
            result
                .error
                .as_deref()
                .is_some_and(|error| { error.contains("save") && !error.contains("Alice") })
        );
        assert!(clipboard.text.is_some());
    }

    #[test]
    fn export_saved_file_plus_clipboard_failure_is_failure() {
        let dir = tempfile::tempdir().unwrap();
        let mut clipboard = FakeClipboard {
            fail: true,
            ..FakeClipboard::default()
        };
        let result = export_with(dir.path(), &fixture_snapshot(), &mut clipboard);
        assert!(
            result
                .snapshot_path
                .as_ref()
                .is_some_and(|path| path.exists())
        );
        assert!(!result.copied);
        assert!(result.error.as_deref().is_some_and(|error| {
            error.contains("clipboard") && !error.contains("clipboard-secret")
        }));
    }

    #[test]
    fn export_both_failures_are_reported() {
        let dir = tempfile::tempdir().unwrap();
        let not_a_directory = dir.path().join("not-a-directory");
        std::fs::write(&not_a_directory, "file").unwrap();
        let mut clipboard = FakeClipboard {
            fail: true,
            ..FakeClipboard::default()
        };
        let result = export_with(&not_a_directory, &fixture_snapshot(), &mut clipboard);
        assert!(result.snapshot_path.is_none());
        assert!(!result.copied);
        let error = result.error.unwrap();
        assert!(error.contains("save"));
        assert!(error.contains("clipboard"));
    }

    #[test]
    fn export_clipboard_receives_final_redacted_bounded_snapshot() {
        let dir = tempfile::tempdir().unwrap();
        let mut snapshot = fixture_snapshot();
        snapshot.settings = format!("token=export-secret path={}", dir.path().display());
        snapshot.log_tail = "clipboard=private-export\n".into();
        let mut clipboard = FakeClipboard::default();
        let result = export_with(dir.path(), &snapshot, &mut clipboard);
        assert!(result.copied);
        let copied = clipboard.text.unwrap();
        assert!(copied.len() <= 128 * 1024);
        assert!(!copied.contains("export-secret"));
        assert!(!copied.contains("private-export"));
        assert!(!copied.contains(&dir.path().display().to_string()));
        let saved = std::fs::read_to_string(result.snapshot_path.unwrap()).unwrap();
        assert_eq!(saved, copied);
    }

    #[test]
    fn logger_init_runs_in_an_isolated_child_process() {
        let dir = tempfile::tempdir().unwrap();
        let data_dir = dir.path().join("Foo Bar").join("Jörg");
        std::fs::create_dir_all(&data_dir).unwrap();
        let output = child_output("diagnostics::tests::logger_init_child", &data_dir);
        assert_child_success(&output);
    }

    #[test]
    fn logger_init_child() {
        if std::env::var_os(CHILD_MARKER).is_none() {
            return;
        }
        let dir = PathBuf::from(std::env::var_os(CHILD_DATA_DIR).unwrap());
        let initialized_status = init(&dir).unwrap();
        assert!(initialized_status.initialized);
        assert_eq!(initialized_status.log_dir, Some(dir.join("logs")));
        assert!(initialized_status.last_error.is_none());
        assert_eq!(status(), initialized_status);

        let data = r"C:\Users\Alice\AppData\Local\Xinghe Launcher";
        info!(target: "diagnostics-test", "path={data} token=child-secret Authorization: Bearer child-header clipboard=child-clipboard");
        info!(target: "diagnostics-test", "Clipboard: hello private world\nnext=ok\nclipboard=hello private world\nclipboard_text=hello private world\nClipboard data: hello private world\nnext=ok");
        info!(target: "diagnostics-test", "auth=Bearer child-auth-secret");
        let root = dir.to_string_lossy().into_owned();
        let mixed_separators = root.replacen('\\', "/", 1);
        let uppercase_root = root.to_uppercase();
        info!(target: "diagnostics-test", "path={mixed_separators}/state.json\npath={uppercase_root}/state.json");
        log::debug!("debug must be filtered");
        let text = std::fs::read_to_string(dir.join("logs/launcher.log")).unwrap();
        assert!(text.contains("INFO"));
        assert!(text.contains("diagnostics-test"));
        for secret in [
            "Alice",
            "child-secret",
            "child-header",
            "child-clipboard",
            "child-auth-secret",
            "hello",
            "private",
            "world",
        ] {
            assert!(!text.contains(secret), "leaked {secret}: {text}");
        }
        assert_eq!(text.matches("next=ok").count(), 2);
        assert_eq!(text.matches("path=<data-dir>/state.json").count(), 2);
        for secret in ["Foo Bar", "FOO BAR", "Jörg", "JÖRG"] {
            assert!(!text.contains(secret), "leaked {secret}: {text}");
        }
        assert!(!text.contains("debug must be filtered"));

        let state = STATE.get().unwrap();
        let guard = state.lock().unwrap();
        let (sender, receiver) = mpsc::channel();
        std::thread::spawn(move || {
            info!(target: "diagnostics-test", "must not block");
            sender.send(()).unwrap();
        });
        assert!(receiver.recv_timeout(Duration::from_secs(1)).is_ok());
        drop(guard);

        std::fs::create_dir(dir.join("logs/launcher.log.2")).unwrap();
        for _ in 0..130 {
            info!(target: "diagnostics-test", "{}", "x".repeat(4000));
        }
        let status = status();
        assert!(
            status
                .last_error
                .as_deref()
                .is_some_and(|error| error.contains("rotate") && !error.contains("Alice"))
        );
        assert!(
            std::fs::metadata(dir.join("logs/launcher.log"))
                .unwrap()
                .len()
                <= 512 * 1024
        );
    }

    #[test]
    fn logger_panic_hook_runs_in_an_isolated_child_process() {
        let dir = tempfile::tempdir().unwrap();
        let output = child_output("diagnostics::tests::logger_panic_hook_child", dir.path());
        assert_child_success(&output);
    }

    #[test]
    fn logger_panic_hook_child() {
        if std::env::var_os(CHILD_MARKER).is_none() {
            return;
        }
        let dir = PathBuf::from(std::env::var_os(CHILD_DATA_DIR).unwrap());
        let previous_hook_marker = dir.join("previous-hook-called");
        let marker = previous_hook_marker.clone();
        panic::set_hook(Box::new(move |_| {
            std::fs::write(&marker, b"called").unwrap();
        }));
        init(&dir).unwrap();

        let data = r"C:\Users\Alice\AppData\Local\Xinghe Launcher";
        let panic_result = std::panic::catch_unwind(|| {
            panic!("panic_token=panic-secret path={data}");
        });
        assert!(panic_result.is_err());
        assert_eq!(std::fs::read(&previous_hook_marker).unwrap(), b"called");
        let text = std::fs::read_to_string(dir.join("logs/launcher.log")).unwrap();
        assert!(text.contains("panic"));
        assert!(!text.contains("Alice"));
        assert!(!text.contains("panic-secret"));

        std::fs::remove_file(&previous_hook_marker).unwrap();
        let state = STATE.get().unwrap();
        let guard = state.lock().unwrap();
        let (sender, receiver) = mpsc::channel();
        let thread = std::thread::spawn(move || {
            let panicked = std::panic::catch_unwind(|| panic!("contended-panic-marker")).is_err();
            sender.send(panicked).unwrap();
            panicked
        });
        let completed_while_locked = receiver.recv_timeout(Duration::from_secs(1)).is_ok();
        let text_while_locked = std::fs::read_to_string(dir.join("logs/launcher.log")).unwrap();
        drop(guard);

        let panicked = thread.join().unwrap();
        if !completed_while_locked {
            eprintln!("panic thread waited for the logger lock");
        }
        assert!(
            completed_while_locked,
            "panic thread waited for the logger lock"
        );
        assert!(panicked);
        assert_eq!(std::fs::read(&previous_hook_marker).unwrap(), b"called");
        assert!(!text_while_locked.contains("contended-panic-marker"));

        info!(target: "diagnostics-test", "after-contention-release");
        let text = std::fs::read_to_string(dir.join("logs/launcher.log")).unwrap();
        assert!(text.contains("after-contention-release"));
    }

    #[test]
    fn logger_init_failure_runs_in_an_isolated_child_process() {
        let dir = tempfile::tempdir().unwrap();
        let not_a_directory = dir.path().join("Alice/not-a-directory");
        std::fs::create_dir_all(not_a_directory.parent().unwrap()).unwrap();
        std::fs::write(&not_a_directory, "file").unwrap();
        let output = child_output(
            "diagnostics::tests::logger_init_failure_child",
            &not_a_directory,
        );
        assert_child_success(&output);
    }

    #[test]
    fn logger_init_failure_child() {
        if std::env::var_os(CHILD_MARKER).is_none() {
            return;
        }
        let dir = PathBuf::from(std::env::var_os(CHILD_DATA_DIR).unwrap());
        let error = init(&dir).unwrap_err();
        assert!(!error.contains("Alice"));
        let failed_status = status();
        assert!(!failed_status.initialized);
        assert!(
            failed_status
                .last_error
                .is_some_and(|error| !error.contains("Alice"))
        );

        let valid_dir = dir.with_file_name("valid-diagnostics");
        let recovered = init(&valid_dir).unwrap();
        assert!(recovered.initialized);
        assert_eq!(recovered.log_dir, Some(valid_dir.join("logs")));
        assert!(recovered.last_error.is_none());
        assert_eq!(status(), recovered);
        info!(target: "diagnostics-test", "recovered-log-marker");
        let text = std::fs::read_to_string(valid_dir.join("logs/launcher.log")).unwrap();
        assert!(text.contains("recovered-log-marker"));
    }
}
