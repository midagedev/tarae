//! Program status: OSC 7501 records (Program Status Protocol, rev 0.4), OSC 133 shell marks, explicit reports,
//! and the one answer a caller wants out of them.

use crate::table::Table;

/// The longest OSC 7501 body that is read at all.
pub(crate) const MAX_BODY: usize = 4096;
const MAX_KEY: usize = 16;
const MAX_ID: usize = 128;
const MAX_SEGMENT: usize = 32;
const MAX_DEPTH: usize = 8;
const MAX_TITLE_ENCODED: usize = 256;
const MAX_TITLE: usize = 192;
const MAX_MSG_ENCODED: usize = 2732;
const MAX_MSG: usize = 2048;
const MAX_RECORDS: usize = 256;

/// What the reply to the `?` query says after `ESC ] 7501 ;`.
pub(crate) const QUERY_REPLY: &str =
    "?:states=idle,working,done,blocked,error:kinds=permission,question,auth";

/// The state of one task, as a program reports it.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum TaskState {
    Idle,
    Working,
    Done,
    Blocked,
    Error,
}

impl TaskState {
    /// The protocol's word for the state.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            TaskState::Idle => "idle",
            TaskState::Working => "working",
            TaskState::Done => "done",
            TaskState::Blocked => "blocked",
            TaskState::Error => "error",
        }
    }
}

/// Why a task is blocked.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum BlockedKind {
    Permission,
    Question,
    Auth,
}

impl BlockedKind {
    /// The protocol's word for the kind.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            BlockedKind::Permission => "permission",
            BlockedKind::Question => "question",
            BlockedKind::Auth => "auth",
        }
    }
}

/// One record: what a program last said about one task id.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TaskStatus {
    pub state: TaskState,
    /// Only with [`TaskState::Blocked`].
    pub kind: Option<BlockedKind>,
    /// 0–100. Only with working or blocked.
    pub progress: Option<u8>,
    pub app: Option<String>,
    pub title: Option<String>,
    pub message: Option<String>,
}

impl TaskStatus {
    /// A record that says only its state.
    #[must_use]
    pub const fn new(state: TaskState) -> TaskStatus {
        TaskStatus {
            state,
            kind: None,
            progress: None,
            app: None,
            title: None,
            message: None,
        }
    }
}

/// The state of the whole session.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum SessionState {
    /// Nothing has said. Not the same as idle.
    #[default]
    Unknown,
    Idle,
    Working,
    Done,
    Blocked,
    Error,
}

impl From<TaskState> for SessionState {
    fn from(state: TaskState) -> SessionState {
        session_state(state)
    }
}

fn session_state(state: TaskState) -> SessionState {
    match state {
        TaskState::Idle => SessionState::Idle,
        TaskState::Working => SessionState::Working,
        TaskState::Done => SessionState::Done,
        TaskState::Blocked => SessionState::Blocked,
        TaskState::Error => SessionState::Error,
    }
}

/// How [`ProgramStatus::state`] is known. Strongest first.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum StatusSource {
    /// The daemon was told ([`crate::Terminal::report`]), e.g. by a hook running `tarae report`.
    Reported,
    /// The program's own OSC 7501 reports.
    Osc7501,
    /// Shell prompt marks: a command is running between `C` and `D`.
    Osc133,
    /// Nothing in the byte stream says.
    #[default]
    None,
}

/// What is known about the program from what it wrote, and how.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ProgramStatus {
    pub state: SessionState,
    pub source: StatusSource,
    /// The OSC 7501 records by task id; the root record is `""`.
    pub tasks: Table<String, TaskStatus>,
    /// Set when `state` is blocked and the record that decided it gave a kind.
    pub blocked_kind: Option<BlockedKind>,
    /// From the record that decided `state`.
    pub progress: Option<u8>,
    /// From the record that decided `state`, or its nearest ancestor that named one.
    pub app: Option<String>,
    /// From the record that decided `state`.
    pub message: Option<String>,
}

impl ProgramStatus {
    /// The states a program stated in the byte stream, as the sequences that would state them again: fed after
    /// a snapshot they put back what the bytes before it had said. Of the messages only that of the first
    /// blocked task is there, the one a person has to read; titles and progress are left out, and so is what [`crate::Terminal::report`] was told, which never was in the stream.
    #[must_use]
    pub fn replay(&self) -> Vec<u8> {
        let mut out = String::new();
        let mut asks = false;
        for (id, task) in self.tasks.iter() {
            out.push_str("\x1b]7501;");
            if !id.is_empty() {
                out.push_str("id=");
                out.push_str(id);
                out.push(':');
            }
            out.push_str("state=");
            out.push_str(task.state.as_str());
            if let Some(kind) = task.kind {
                out.push_str(":kind=");
                out.push_str(kind.as_str());
            }
            if task.state == TaskState::Blocked && !asks {
                asks = true;
                if let Some(message) = &task.message {
                    out.push_str(":msg=");
                    to_base64(message.as_bytes(), &mut out);
                }
            }
            out.push_str("\x1b\\");
        }
        match self.source {
            // It has taken back all that it had said.
            StatusSource::Osc7501 if self.tasks.is_empty() => {
                out.push_str("\x1b]7501;state=clear\x1b\\");
            }
            StatusSource::Osc133 if self.state == SessionState::Working => {
                out.push_str("\x1b]133;C\x1b\\");
            }
            // The shell waits at its prompt.
            StatusSource::Osc133 => out.push_str("\x1b]133;D\x1b\\"),
            _ => {}
        }
        out.into_bytes()
    }
}

/// An OSC 133 shell-integration mark.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum PromptMark {
    /// `A`: the shell is about to draw its prompt.
    PromptStart,
    /// `B`: the prompt ended; what follows is the user's command line.
    CommandStart,
    /// `C`: the command was submitted; what follows is its output.
    OutputStart,
    /// `D`: the command finished.
    CommandEnd { exit_code: Option<i32> },
}

pub(crate) enum Osc7501 {
    /// The `?` feature query.
    Query,
    /// A report; the table may have changed.
    Report,
    /// Not a valid report. Nothing changed.
    Ignored,
}

#[derive(Clone, Debug)]
struct Record {
    status: TaskStatus,
    updated: u64,
}

#[derive(Clone, Debug, Default)]
pub(crate) struct StatusTable {
    records: Table<String, Record>,
    clock: u64,
    seen_7501: bool,
    seen_133: bool,
    command_running: bool,
    reported: Option<TaskStatus>,
}

fn is_name_byte(byte: u8) -> bool {
    byte.is_ascii_alphanumeric() || matches!(byte, b'_' | b'.' | b'+' | b'-')
}

fn is_name(text: &str) -> bool {
    (1..=MAX_SEGMENT).contains(&text.len()) && text.bytes().all(is_name_byte)
}

fn is_id(text: &str) -> bool {
    if text.len() > MAX_ID {
        return false;
    }
    for (depth, name) in text.split('/').enumerate() {
        if depth == MAX_DEPTH || !is_name(name) {
            return false;
        }
    }
    true
}

fn is_beneath(key: &str, id: &str) -> bool {
    key.len() > id.len() && key.starts_with(id) && key.as_bytes()[id.len()] == b'/'
}

fn is_value_byte(byte: u8) -> bool {
    byte.is_ascii_alphanumeric() || matches!(byte, b'_' | b'.' | b',' | b'+' | b'/' | b'=' | b'-')
}

/// Standard-alphabet base64, padding optional. `None` for anything else.
fn base64(text: &str) -> Option<Vec<u8>> {
    let data = text.trim_end_matches('=');
    if text.len() - data.len() > 2 || data.len() % 4 == 1 {
        return None;
    }
    let mut out = Vec::with_capacity(data.len() / 4 * 3 + 2);
    let mut acc = 0u32;
    let mut bits = 0u32;
    for byte in data.bytes() {
        let six = match byte {
            b'A'..=b'Z' => byte - b'A',
            b'a'..=b'z' => byte - b'a' + 26,
            b'0'..=b'9' => byte - b'0' + 52,
            b'+' => 62,
            b'/' => 63,
            _ => return None,
        };
        acc = (acc << 6) | u32::from(six);
        bits += 6;
        if bits >= 8 {
            bits -= 8;
            out.push(u8::try_from((acc >> bits) & 0xff).ok()?);
        }
    }
    Some(out)
}

/// Appends the bytes as base64, padded.
pub(crate) fn to_base64(bytes: &[u8], out: &mut String) {
    let mut rest = bytes;
    while let [a, b, c, after @ ..] = rest {
        let bits = (u32::from(*a) << 16) | (u32::from(*b) << 8) | u32::from(*c);
        out.push(letter(bits >> 18));
        out.push(letter(bits >> 12));
        out.push(letter(bits >> 6));
        out.push(letter(bits));
        rest = after;
    }
    match rest {
        [a] => {
            out.push(letter(u32::from(*a) >> 2));
            out.push(letter(u32::from(*a) << 4));
            out.push_str("==");
        }
        [a, b] => {
            let bits = (u32::from(*a) << 8) | u32::from(*b);
            out.push(letter(bits >> 10));
            out.push(letter(bits >> 4));
            out.push(letter(bits << 2));
            out.push('=');
        }
        _ => {}
    }
}

/// The letter for the lowest six bits.
fn letter(bits: u32) -> char {
    const LETTERS: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    char::from(LETTERS[(bits & 63) as usize])
}

/// A base64 text field. `Err` means the whole report is to be discarded.
fn text_field(value: &str, max_encoded: usize, max_decoded: usize) -> Result<String, ()> {
    if value.len() > max_encoded {
        return Err(());
    }
    let bytes = base64(value).ok_or(())?;
    let text = String::from_utf8(bytes).map_err(|_| ())?;
    if text.len() > max_decoded || text.chars().any(char::is_control) {
        return Err(());
    }
    Ok(text)
}

/// What the body of one `OSC 7501 ; body ST` says.
enum Said<'a> {
    /// The `?` feature query.
    Query,
    /// `state=clear`, for this id.
    Clear(&'a str),
    /// The state of the task with this id.
    Task(&'a str, TaskStatus),
    /// Not a valid report.
    Nothing,
}

/// A pair that is not `key=value` in the protocol's alphabet is skipped and the rest of the report still counts.
fn read_pairs(body: &str) -> Vec<(&str, &str)> {
    let mut pairs: Vec<(&str, &str)> = Vec::new();
    for pair in body.split(':') {
        let Some((key, value)) = pair.split_once('=') else {
            continue;
        };
        let (key, value) = (key.trim(), value.trim());
        let key_ok =
            (1..=MAX_KEY).contains(&key.len()) && key.bytes().all(|byte| byte.is_ascii_lowercase());
        if key_ok && value.bytes().all(is_value_byte) {
            pairs.push((key, value));
        }
    }
    pairs
}

/// Later pairs replace earlier ones.
fn field<'a>(pairs: &[(&'a str, &'a str)], name: &str) -> Option<&'a str> {
    pairs.iter().rev().find(|it| it.0 == name).map(|it| it.1)
}

/// Reads a report whole before the table is touched: a discarded report changes nothing.
fn read_report(body: &[u8]) -> Said<'_> {
    if body.len() > MAX_BODY {
        return Said::Nothing;
    }
    let Ok(body) = std::str::from_utf8(body) else {
        return Said::Nothing;
    };
    if body.trim() == "?" {
        return Said::Query;
    }
    let pairs = read_pairs(body);
    let id = field(&pairs, "id").unwrap_or("");
    if !id.is_empty() && !is_id(id) {
        return Said::Nothing;
    }
    let state = match field(&pairs, "state") {
        Some("idle") => TaskState::Idle,
        Some("working") => TaskState::Working,
        Some("done") => TaskState::Done,
        Some("blocked") => TaskState::Blocked,
        Some("error") => TaskState::Error,
        Some("clear") => return Said::Clear(id),
        _ => return Said::Nothing,
    };
    let Ok(title) = field(&pairs, "title")
        .map(|value| text_field(value, MAX_TITLE_ENCODED, MAX_TITLE))
        .transpose()
    else {
        return Said::Nothing;
    };
    let Ok(message) = field(&pairs, "msg")
        .map(|value| text_field(value, MAX_MSG_ENCODED, MAX_MSG))
        .transpose()
    else {
        return Said::Nothing;
    };
    let kind = match field(&pairs, "kind") {
        Some("permission") => Some(BlockedKind::Permission),
        Some("question") => Some(BlockedKind::Question),
        Some("auth") => Some(BlockedKind::Auth),
        _ => None,
    };
    let progress = field(&pairs, "progress")
        .and_then(|value| value.parse::<u8>().ok())
        .filter(|value| *value <= 100);
    let status = TaskStatus {
        state,
        kind: kind.filter(|_| state == TaskState::Blocked),
        progress: progress.filter(|_| matches!(state, TaskState::Working | TaskState::Blocked)),
        app: field(&pairs, "app")
            .filter(|value| is_name(value))
            .map(String::from),
        title,
        message,
    };
    Said::Task(id, status)
}

impl StatusTable {
    /// Applies the body of one `OSC 7501 ; body ST`.
    pub(crate) fn osc_7501(&mut self, body: &[u8]) -> Osc7501 {
        let (id, status) = match read_report(body) {
            Said::Nothing => return Osc7501::Ignored,
            Said::Query => return Osc7501::Query,
            Said::Clear(id) => {
                self.seen_7501 = true;
                self.clear(id);
                return Osc7501::Report;
            }
            Said::Task(id, status) => (id, status),
        };
        self.seen_7501 = true;
        self.clock += 1;
        // A report replaces its record whole: keys it leaves out are gone.
        self.records.insert(
            id.to_owned(),
            Record {
                status,
                updated: self.clock,
            },
        );
        if self.records.len() > MAX_RECORDS
            && let Some(oldest) = self.oldest()
        {
            self.records.remove(&oldest);
        }
        Osc7501::Report
    }

    /// The id of the record that was updated the longest ago.
    fn oldest(&self) -> Option<String> {
        let mut best = None;
        let mut lowest = u64::MAX;
        for (id, record) in self.records.iter() {
            if best.is_none() || record.updated < lowest {
                lowest = record.updated;
                best = Some(id);
            }
        }
        best.cloned()
    }

    /// `clear` removes the record and every record beneath it; on the root, every record.
    fn clear(&mut self, id: &str) {
        if id.is_empty() {
            self.records.clear();
        } else {
            self.records
                .retain(|key, _| key != id && !is_beneath(key, id));
        }
    }

    pub(crate) fn prompt_mark(&mut self, mark: PromptMark) {
        self.seen_133 = true;
        match mark {
            PromptMark::PromptStart => {
                self.command_running = false;
                // The protocol: a new shell prompt means the program that was working or blocked is gone.
                self.records.retain(|_, record| {
                    !matches!(record.status.state, TaskState::Working | TaskState::Blocked)
                });
            }
            PromptMark::CommandStart => {}
            PromptMark::OutputStart => self.command_running = true,
            PromptMark::CommandEnd { .. } => self.command_running = false,
        }
    }

    /// A full terminal reset (RIS) drops what the byte stream said. An explicit report is not from the stream.
    pub(crate) fn reset(&mut self) {
        let reported = self.reported.take();
        *self = StatusTable {
            reported,
            ..StatusTable::default()
        };
    }

    pub(crate) fn report(&mut self, status: Option<TaskStatus>) {
        self.reported = status;
    }

    /// Takes back a status computed earlier (a checkpoint). The table then answers `aggregate()` with it.
    pub(crate) fn restore(&mut self, status: &ProgramStatus) {
        *self = StatusTable::default();
        for (id, task) in status.tasks.iter() {
            self.clock += 1;
            self.records.insert(
                id.clone(),
                Record {
                    status: task.clone(),
                    updated: self.clock,
                },
            );
        }
        match status.source {
            StatusSource::Reported => {
                self.seen_7501 = !status.tasks.is_empty();
                let state = match status.state {
                    SessionState::Unknown => None,
                    SessionState::Idle => Some(TaskState::Idle),
                    SessionState::Working => Some(TaskState::Working),
                    SessionState::Done => Some(TaskState::Done),
                    SessionState::Blocked => Some(TaskState::Blocked),
                    SessionState::Error => Some(TaskState::Error),
                };
                self.reported = state.map(|state| TaskStatus {
                    state,
                    kind: status.blocked_kind,
                    progress: status.progress,
                    app: status.app.clone(),
                    title: None,
                    message: status.message.clone(),
                });
            }
            StatusSource::Osc7501 => self.seen_7501 = true,
            StatusSource::Osc133 => {
                self.seen_133 = true;
                self.command_running = status.state == SessionState::Working;
            }
            StatusSource::None => {}
        }
    }

    fn inherited_app(&self, id: &str) -> Option<String> {
        let mut id = id;
        loop {
            if let Some(app) = self
                .records
                .get(id)
                .and_then(|record| record.status.app.as_ref())
            {
                return Some(app.clone());
            }
            if id.is_empty() {
                return None;
            }
            id = id.rsplit_once('/').map_or("", |(parent, _)| parent);
        }
    }

    pub(crate) fn aggregate(&self) -> ProgramStatus {
        let mut tasks = Table::new();
        for (id, record) in self.records.iter() {
            tasks.insert(id.clone(), record.status.clone());
        }
        let decider = if self.reported.is_none() && self.seen_7501 {
            self.decider()
        } else {
            None
        };
        let (state, source) = self.stated(decider.map(|(_, record)| record.status.state));
        let (status, app) = match (&self.reported, decider) {
            (Some(reported), _) => (Some(reported), reported.app.clone()),
            (None, Some((id, record))) => (Some(&record.status), self.inherited_app(id)),
            (None, None) => (None, None),
        };
        ProgramStatus {
            state,
            source,
            tasks,
            blocked_kind: status.and_then(|status| status.kind),
            progress: status.and_then(|status| status.progress),
            app,
            message: status.and_then(|status| status.message.clone()),
        }
    }

    /// The state of the session, if this is the state of the record that decides, and how it is known.
    fn stated(&self, decider: Option<TaskState>) -> (SessionState, StatusSource) {
        if let Some(reported) = &self.reported {
            return (session_state(reported.state), StatusSource::Reported);
        }
        if self.seen_7501 {
            let state = match decider {
                Some(state) => session_state(state),
                None => SessionState::Unknown,
            };
            return (state, StatusSource::Osc7501);
        }
        if !self.seen_133 {
            return (SessionState::Unknown, StatusSource::None);
        }
        if self.command_running {
            (SessionState::Working, StatusSource::Osc133)
        } else {
            (SessionState::Idle, StatusSource::Osc133)
        }
    }

    /// The record that decides: the first of those with the lowest `rank`.
    fn decider(&self) -> Option<(&String, &Record)> {
        let mut best = None;
        let mut lowest = 6; // more than any rank
        for (id, record) in self.records.iter() {
            let rank = rank(record.status.state, id.is_empty());
            if rank < lowest {
                lowest = rank;
                best = Some((id, record));
            }
        }
        best
    }
}

/// A task that waits for a person makes the session blocked, whatever else runs beside it: nothing but an answer ends
/// that. Then any task working makes it working, whatever the root says; then error; then what the root says. The map
/// is ordered, so ties are decided the same way every time.
fn rank(state: TaskState, is_root: bool) -> u8 {
    match state {
        TaskState::Blocked => 0,
        TaskState::Working => 1,
        TaskState::Error => 2,
        TaskState::Done | TaskState::Idle if is_root => 3,
        TaskState::Done => 4,
        TaskState::Idle => 5,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const STATES: [TaskState; 5] = [
        TaskState::Idle,
        TaskState::Working,
        TaskState::Done,
        TaskState::Blocked,
        TaskState::Error,
    ];

    /// The rule said in another way: one search after the other.
    fn by_searching(records: &Table<String, Record>) -> Option<&String> {
        let first = |state| {
            records
                .iter()
                .find(|(_, record)| record.status.state == state)
        };
        first(TaskState::Blocked)
            .or_else(|| first(TaskState::Working))
            .or_else(|| first(TaskState::Error))
            .or_else(|| records.iter().find(|(id, _)| id.is_empty()))
            .or_else(|| first(TaskState::Done))
            .or_else(|| records.iter().next())
            .map(|(id, _)| id)
    }

    #[test]
    fn the_decider_is_the_one_that_the_searches_find_in_every_small_table() {
        // Each of the root and four tasks is absent or in one of five states.
        for table in 0..6_usize.pow(5) {
            let mut records = Table::new();
            for (place, id) in ["", "a", "a/b", "b", "c"].iter().enumerate() {
                if let Some(state) = (table / 6_usize.pow(place as u32) % 6).checked_sub(1) {
                    let status = TaskStatus::new(STATES[state]);
                    records.insert((*id).to_owned(), Record { status, updated: 0 });
                }
            }
            let table = StatusTable {
                records,
                seen_7501: true,
                ..StatusTable::default()
            };
            let decider = table.decider().map(|(id, _)| id);
            assert_eq!(decider, by_searching(&table.records), "{table:?}");
        }
    }

    /// A group of base64 stands by itself, so with groups of three bytes and every shorter end all is said.
    #[test]
    fn base64_comes_back_whatever_it_holds() {
        let mut text = String::new();
        let mut check = |bytes: &[u8]| {
            text.clear();
            to_base64(bytes, &mut text);
            assert_eq!(text.len(), bytes.len().div_ceil(3) * 4);
            assert!(text.bytes().all(is_value_byte));
            assert_eq!(base64(&text).as_deref(), Some(bytes), "{text}");
        };
        for a in 0..=255 {
            check(&[a]);
            for b in 0..=255 {
                check(&[a, b]);
                // Each of the third byte's bits, alone and with the others.
                for c in [0, 1, 2, 4, 8, 16, 32, 64, 128, 255] {
                    check(&[a, b, c]);
                    check(&[c, b, a]);
                }
            }
        }
    }
}
