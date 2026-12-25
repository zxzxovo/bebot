use std::collections::HashMap;
use std::sync::{Arc, Mutex};

use tokio::sync::broadcast;
use uuid::Uuid;

use crate::types::{ChatMessageDto, LiveReplyPhase, LiveReplySnapshotDto, StreamToolEvent};

const BROADCAST_CAPACITY: usize = 256;

#[derive(Debug, Clone)]
pub enum LiveReplyEvent {
    Snapshot(LiveReplySnapshotDto),
    Delta {
        conversation_id: String,
        run_id: String,
        delta: String,
    },
    Tool {
        conversation_id: String,
        run_id: String,
        tool: StreamToolEvent,
    },
    Message {
        conversation_id: String,
        message: ChatMessageDto,
    },
    Done {
        conversation_id: String,
        run_id: String,
        message: ChatMessageDto,
    },
    Error {
        conversation_id: String,
        run_id: String,
        error: String,
    },
    Cleared {
        conversation_id: String,
        run_id: String,
    },
}

impl LiveReplyEvent {
    pub fn conversation_id(&self) -> &str {
        match self {
            LiveReplyEvent::Snapshot(s) => &s.conversation_id,
            LiveReplyEvent::Delta {
                conversation_id, ..
            }
            | LiveReplyEvent::Tool {
                conversation_id, ..
            }
            | LiveReplyEvent::Message {
                conversation_id, ..
            }
            | LiveReplyEvent::Done {
                conversation_id, ..
            }
            | LiveReplyEvent::Error {
                conversation_id, ..
            }
            | LiveReplyEvent::Cleared {
                conversation_id, ..
            } => conversation_id,
        }
    }
}

/// Lightweight per-conversation tracker for active in-flight bot replies (QQ / Telegram).
/// Lets the control panel show real-time thinking animations, tool chips, progressive text
/// streaming, and failure states without introducing a heavy global event bus.
#[derive(Clone)]
pub struct LiveReplyHub {
    active: Arc<Mutex<HashMap<String, LiveReplySnapshotDto>>>,
    tx: broadcast::Sender<LiveReplyEvent>,
}

impl Default for LiveReplyHub {
    fn default() -> Self {
        Self::new()
    }
}

impl LiveReplyHub {
    pub fn new() -> Self {
        let (tx, _) = broadcast::channel(BROADCAST_CAPACITY);
        Self {
            active: Arc::new(Mutex::new(HashMap::new())),
            tx,
        }
    }

    pub fn subscribe(&self) -> broadcast::Receiver<LiveReplyEvent> {
        self.tx.subscribe()
    }

    pub fn snapshot(&self, conversation_id: &str) -> Option<LiveReplySnapshotDto> {
        self.active
            .lock()
            .ok()
            .and_then(|map| map.get(conversation_id).cloned())
    }

    pub fn publish_message(&self, conversation_id: &str, message: &ChatMessageDto) {
        let _ = self.tx.send(LiveReplyEvent::Message {
            conversation_id: conversation_id.to_string(),
            message: message.clone(),
        });
    }

    pub fn begin(&self, conversation_id: &str) -> LiveReplyGuard {
        let run_id = format!("live-{}", Uuid::new_v4().simple());
        let snapshot = LiveReplySnapshotDto {
            conversation_id: conversation_id.to_string(),
            run_id: run_id.clone(),
            phase: LiveReplyPhase::Thinking,
            text: String::new(),
            tools: Vec::new(),
            error: None,
        };
        if let Ok(mut map) = self.active.lock() {
            map.insert(conversation_id.to_string(), snapshot.clone());
        }
        let _ = self.tx.send(LiveReplyEvent::Snapshot(snapshot));
        LiveReplyGuard {
            hub: self.clone(),
            conversation_id: conversation_id.to_string(),
            run_id,
            finished: false,
        }
    }

    fn remove_if_current(&self, conversation_id: &str, run_id: &str) -> bool {
        if let Ok(mut map) = self.active.lock()
            && map
                .get(conversation_id)
                .is_some_and(|entry| entry.run_id == run_id)
        {
            map.remove(conversation_id);
            return true;
        }
        false
    }
}

fn merge_tool_event(tools: &mut Vec<StreamToolEvent>, ev: StreamToolEvent) {
    if ev.status == "running" {
        tools.push(ev);
        return;
    }
    if let Some(slot) = tools
        .iter_mut()
        .rev()
        .find(|item| item.tool_name == ev.tool_name && item.status == "running")
    {
        *slot = ev;
    } else {
        tools.push(ev);
    }
}

/// RAII guard for one active inbound bot reply. Guarantees cleanup + error broadcast if the
/// task is cancelled or dropped unexpectedly so the UI never gets stuck in "thinking".
pub struct LiveReplyGuard {
    hub: LiveReplyHub,
    conversation_id: String,
    run_id: String,
    finished: bool,
}

impl LiveReplyGuard {
    pub fn append_delta(&self, delta: &str) {
        if delta.is_empty() {
            return;
        }
        if let Ok(mut map) = self.hub.active.lock()
            && let Some(entry) = map.get_mut(&self.conversation_id)
            && entry.run_id == self.run_id
        {
            entry.phase = LiveReplyPhase::Streaming;
            entry.text.push_str(delta);
        }
        let _ = self.hub.tx.send(LiveReplyEvent::Delta {
            conversation_id: self.conversation_id.clone(),
            run_id: self.run_id.clone(),
            delta: delta.to_string(),
        });
    }

    pub fn push_tool(&self, tool: StreamToolEvent) {
        if let Ok(mut map) = self.hub.active.lock()
            && let Some(entry) = map.get_mut(&self.conversation_id)
            && entry.run_id == self.run_id
        {
            merge_tool_event(&mut entry.tools, tool.clone());
        }
        let _ = self.hub.tx.send(LiveReplyEvent::Tool {
            conversation_id: self.conversation_id.clone(),
            run_id: self.run_id.clone(),
            tool,
        });
    }

    pub fn complete(mut self, message: &ChatMessageDto) {
        self.finished = true;
        self.hub
            .remove_if_current(&self.conversation_id, &self.run_id);
        let _ = self.hub.tx.send(LiveReplyEvent::Done {
            conversation_id: self.conversation_id.clone(),
            run_id: self.run_id.clone(),
            message: message.clone(),
        });
    }

    pub fn fail(mut self, error: impl Into<String>) {
        self.finished = true;
        self.hub
            .remove_if_current(&self.conversation_id, &self.run_id);
        let _ = self.hub.tx.send(LiveReplyEvent::Error {
            conversation_id: self.conversation_id.clone(),
            run_id: self.run_id.clone(),
            error: error.into(),
        });
    }

    pub fn clear(mut self) {
        self.finished = true;
        self.hub
            .remove_if_current(&self.conversation_id, &self.run_id);
        let _ = self.hub.tx.send(LiveReplyEvent::Cleared {
            conversation_id: self.conversation_id.clone(),
            run_id: self.run_id.clone(),
        });
    }
}

impl Drop for LiveReplyGuard {
    fn drop(&mut self) {
        if self.finished {
            return;
        }
        if self
            .hub
            .remove_if_current(&self.conversation_id, &self.run_id)
        {
            let _ = self.hub.tx.send(LiveReplyEvent::Error {
                conversation_id: self.conversation_id.clone(),
                run_id: self.run_id.clone(),
                error: "回复生成已中断".to_string(),
            });
        }
    }
}

/// Filters out an optional leading `[[reply]]` or `[[plain]]` directive while streaming text
/// chunks to the UI, buffering only while the initial characters could still match a directive.
pub struct LiveDirectiveFilter {
    state: FilterState,
}

enum FilterState {
    Pending(String),
    StrippingLeadingSpace,
    Streaming,
}

impl Default for LiveDirectiveFilter {
    fn default() -> Self {
        Self::new()
    }
}

impl LiveDirectiveFilter {
    pub fn new() -> Self {
        Self {
            state: FilterState::Pending(String::new()),
        }
    }

    pub fn push(&mut self, chunk: &str) -> String {
        if chunk.is_empty() {
            return String::new();
        }
        match &mut self.state {
            FilterState::Streaming => chunk.to_string(),
            FilterState::StrippingLeadingSpace => {
                let trimmed = chunk.trim_start();
                if trimmed.is_empty() {
                    String::new()
                } else {
                    self.state = FilterState::Streaming;
                    trimmed.to_string()
                }
            }
            FilterState::Pending(buf) => {
                buf.push_str(chunk);
                let trimmed = buf.trim_start();
                if trimmed.is_empty() {
                    return String::new();
                }
                for tag in ["[[reply]]", "[[plain]]"] {
                    if let Some(prefix) = trimmed.get(..tag.len())
                        && prefix.eq_ignore_ascii_case(tag)
                    {
                        let rest = trimmed[tag.len()..].trim_start().to_string();
                        if rest.is_empty() {
                            self.state = FilterState::StrippingLeadingSpace;
                            return String::new();
                        }
                        self.state = FilterState::Streaming;
                        return rest;
                    }
                    if tag.len() > trimmed.len()
                        && tag
                            .get(..trimmed.len())
                            .is_some_and(|p| p.eq_ignore_ascii_case(trimmed))
                    {
                        return String::new();
                    }
                }
                let flushed = std::mem::take(buf);
                self.state = FilterState::Streaming;
                flushed
            }
        }
    }

    /// Flush any buffered characters at the end of a stream (e.g. a lone `"["` that never became a tag).
    pub fn finish(&mut self) -> String {
        match &mut self.state {
            FilterState::Pending(buf) => {
                let out = std::mem::take(buf);
                self.state = FilterState::Streaming;
                out
            }
            FilterState::StrippingLeadingSpace | FilterState::Streaming => String::new(),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum LeakKind {
    DsmlFullwidth,
    DsmlAscii,
    ToolCallsSection,
    ToolCallXml,
}

const LEAK_OPEN_MARKERS: [(&str, LeakKind); 4] = [
    ("<｜DSML｜", LeakKind::DsmlFullwidth),
    ("<|DSML|", LeakKind::DsmlAscii),
    ("<|tool_calls_section_begin|>", LeakKind::ToolCallsSection),
    ("<tool_call>", LeakKind::ToolCallXml),
];

fn match_leak_open(slice: &str) -> Option<(LeakKind, usize)> {
    for (marker, kind) in LEAK_OPEN_MARKERS {
        if slice.starts_with(marker) {
            return Some((kind, marker.len()));
        }
    }
    if let Some(rest) = slice.strip_prefix("<tool_call")
        && rest.starts_with(|c: char| c.is_ascii_whitespace())
    {
        return Some((LeakKind::ToolCallXml, "<tool_call".len()));
    }
    None
}

fn find_tag_end(slice: &str) -> Option<usize> {
    slice.find('>').map(|pos| pos + 1)
}

/// Advance past a leaked tool-call block starting at index 0 of `slice`.
/// Supports nested DSML tags (`<｜DSML｜ calls><｜DSML｜ invoke>...</｜DSML｜ invoke></｜DSML｜ calls>`)
/// and unclosed truncated blocks (consumed to EOF).
fn consume_leaked_block(slice: &str, kind: LeakKind, open_len: usize) -> usize {
    match kind {
        LeakKind::DsmlFullwidth | LeakKind::DsmlAscii => {
            let (open_pat, close_pat) = if kind == LeakKind::DsmlFullwidth {
                ("<｜DSML｜", "</｜DSML｜")
            } else {
                ("<|DSML|", "</|DSML|")
            };
            let mut pos = match find_tag_end(&slice[open_len..]) {
                Some(end) => open_len + end,
                None => return slice.len(),
            };
            let mut depth = 1usize;
            while pos < slice.len() && depth > 0 {
                let rem = &slice[pos..];
                if rem.starts_with(open_pat) {
                    depth += 1;
                    pos += match find_tag_end(&rem[open_pat.len()..]) {
                        Some(end) => open_pat.len() + end,
                        None => return slice.len(),
                    };
                } else if rem.starts_with(close_pat) {
                    depth = depth.saturating_sub(1);
                    pos += match find_tag_end(&rem[close_pat.len()..]) {
                        Some(end) => close_pat.len() + end,
                        None => return slice.len(),
                    };
                } else {
                    pos += rem.chars().next().map(char::len_utf8).unwrap_or(1);
                }
            }
            pos
        }
        LeakKind::ToolCallsSection => {
            const END: &str = "<|tool_calls_section_end|>";
            match slice[open_len..].find(END) {
                Some(rel) => open_len + rel + END.len(),
                None => slice.len(),
            }
        }
        LeakKind::ToolCallXml => {
            const END: &str = "</tool_call>";
            match slice[open_len..].find(END) {
                Some(rel) => open_len + rel + END.len(),
                None => slice.len(),
            }
        }
    }
}

/// Strip leaked model-internal tool-call markup (DeepSeek `<｜DSML｜...>`, `<|DSML|...>`,
/// `<|tool_calls_section_begin|>...`, `<tool_call>...</tool_call>`) from assistant output.
/// Returns `(cleaned_text, had_leak)`.
pub fn strip_leaked_tool_markup(raw: &str) -> (String, bool) {
    if !raw.contains('<') {
        return (raw.to_string(), false);
    }
    let mut out = String::with_capacity(raw.len());
    let mut had_leak = false;
    let mut idx = 0usize;

    while idx < raw.len() {
        let rest = &raw[idx..];
        if let Some((kind, open_len)) = match_leak_open(rest) {
            had_leak = true;
            idx += consume_leaked_block(rest, kind, open_len);
            continue;
        }
        let ch = rest.chars().next().unwrap();
        out.push(ch);
        idx += ch.len_utf8();
    }

    if !had_leak {
        return (raw.to_string(), false);
    }

    // Collapse excessive blank lines left behind after stripping a block.
    let mut collapsed = String::with_capacity(out.len());
    let mut consecutive_newlines = 0usize;
    for ch in out.trim().chars() {
        if ch == '\n' {
            consecutive_newlines += 1;
            if consecutive_newlines <= 2 {
                collapsed.push(ch);
            }
        } else {
            consecutive_newlines = 0;
            collapsed.push(ch);
        }
    }
    (collapsed.trim().to_string(), true)
}

fn could_start_leak_marker(suffix: &str) -> bool {
    if suffix.is_empty() {
        return false;
    }
    for (marker, _) in LEAK_OPEN_MARKERS {
        if marker.starts_with(suffix) {
            return true;
        }
    }
    "<tool_call ".starts_with(suffix)
}

/// Streaming filter that suppresses leaked tool-call markup (`<｜DSML｜...>`, `<tool_call>...`,
/// etc.) in real time while passing normal text through with zero buffering delay.
#[derive(Default)]
pub struct StreamLeakFilter {
    pending: String,
    active_leak: Option<(LeakKind, usize)>,
    had_leak: bool,
}

impl StreamLeakFilter {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn had_leak(&self) -> bool {
        self.had_leak
    }

    pub fn push(&mut self, chunk: &str) -> String {
        if chunk.is_empty() {
            return String::new();
        }
        self.pending.push_str(chunk);
        self.drain(false)
    }

    pub fn finish(&mut self) -> String {
        self.drain(true)
    }

    fn drain(&mut self, eof: bool) -> String {
        let mut out = String::new();
        loop {
            if self.pending.is_empty() {
                break;
            }
            if let Some((kind, depth)) = self.active_leak {
                match kind {
                    LeakKind::DsmlFullwidth | LeakKind::DsmlAscii => {
                        let (open_pat, close_pat) = if kind == LeakKind::DsmlFullwidth {
                            ("<｜DSML｜", "</｜DSML｜")
                        } else {
                            ("<|DSML|", "</|DSML|")
                        };
                        if depth == 0 {
                            self.active_leak = None;
                            continue;
                        }
                        if let Some(lt_pos) = self.pending.find('<') {
                            if lt_pos > 0 {
                                self.pending.drain(..lt_pos);
                            }
                            if self.pending.starts_with(open_pat) {
                                if let Some(end) = find_tag_end(&self.pending[open_pat.len()..]) {
                                    self.pending.drain(..open_pat.len() + end);
                                    self.active_leak = Some((kind, depth + 1));
                                    continue;
                                }
                                break;
                            }
                            if self.pending.starts_with(close_pat) {
                                if let Some(end) = find_tag_end(&self.pending[close_pat.len()..]) {
                                    self.pending.drain(..close_pat.len() + end);
                                    let next_depth = depth.saturating_sub(1);
                                    self.active_leak = if next_depth == 0 {
                                        None
                                    } else {
                                        Some((kind, next_depth))
                                    };
                                    continue;
                                }
                                break;
                            }
                            if !eof
                                && (open_pat.starts_with(&self.pending)
                                    || close_pat.starts_with(&self.pending))
                            {
                                break;
                            }
                            // Drop `<` that is neither open nor close tag inside the leaked block.
                            self.pending.drain(..1);
                            continue;
                        }
                        self.pending.clear();
                        break;
                    }
                    LeakKind::ToolCallsSection => {
                        const END: &str = "<|tool_calls_section_end|>";
                        if let Some(pos) = self.pending.find(END) {
                            self.pending.drain(..pos + END.len());
                            self.active_leak = None;
                            continue;
                        }
                        if eof {
                            self.pending.clear();
                        } else if self.pending.len() > END.len() {
                            let keep = self.pending.len() - END.len();
                            let cut = (keep..self.pending.len())
                                .find(|&i| self.pending.is_char_boundary(i))
                                .unwrap_or(self.pending.len());
                            self.pending.drain(..cut);
                        }
                        break;
                    }
                    LeakKind::ToolCallXml => {
                        const END: &str = "</tool_call>";
                        if let Some(pos) = self.pending.find(END) {
                            self.pending.drain(..pos + END.len());
                            self.active_leak = None;
                            continue;
                        }
                        if eof {
                            self.pending.clear();
                        } else if self.pending.len() > END.len() {
                            let keep = self.pending.len() - END.len();
                            let cut = (keep..self.pending.len())
                                .find(|&i| self.pending.is_char_boundary(i))
                                .unwrap_or(self.pending.len());
                            self.pending.drain(..cut);
                        }
                        break;
                    }
                }
            }

            // Not currently inside a leaked block: flush everything before the first `<`.
            let Some(lt_pos) = self.pending.find('<') else {
                out.push_str(&self.pending);
                self.pending.clear();
                break;
            };
            if lt_pos > 0 {
                out.push_str(&self.pending[..lt_pos]);
                self.pending.drain(..lt_pos);
            }

            if let Some((kind, open_len)) = match_leak_open(&self.pending) {
                self.had_leak = true;
                match kind {
                    LeakKind::DsmlFullwidth | LeakKind::DsmlAscii => {
                        if let Some(end) = find_tag_end(&self.pending[open_len..]) {
                            self.pending.drain(..open_len + end);
                            self.active_leak = Some((kind, 1));
                            continue;
                        }
                        // Wait for closing `>` of the opening DSML tag (or drop at EOF).
                        if eof {
                            self.pending.clear();
                        }
                        break;
                    }
                    LeakKind::ToolCallsSection | LeakKind::ToolCallXml => {
                        self.pending.drain(..open_len);
                        self.active_leak = Some((kind, 1));
                        continue;
                    }
                }
            }

            if !eof && could_start_leak_marker(&self.pending) {
                break;
            }

            // Safe `<` (e.g. `<a>` or `1 < 2`): emit `<` and keep scanning.
            out.push('<');
            self.pending.drain(..1);
        }
        out
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn run_filter(chunks: &[&str]) -> String {
        let mut filter = LiveDirectiveFilter::new();
        let mut out = String::new();
        for chunk in chunks {
            out.push_str(&filter.push(chunk));
        }
        out.push_str(&filter.finish());
        out
    }

    #[test]
    fn directive_filter_hides_reply_and_plain_prefixes_across_chunk_splits() {
        assert_eq!(
            run_filter(&["[", "[re", "ply]", "]", " ", "你好", "世界"]),
            "你好世界"
        );
        assert_eq!(
            run_filter(&["  [[PLAIN]]", "\n\n", "哈哈确实"]),
            "哈哈确实"
        );
        assert_eq!(run_filter(&["直接", "回复"]), "直接回复");
        assert_eq!(run_filter(&["[测试]", " 普通括号"]), "[测试] 普通括号");
        assert_eq!(run_filter(&["["]), "[");
    }

    #[test]
    fn live_reply_guard_cleans_up_and_broadcasts_error_on_drop() {
        let hub = LiveReplyHub::new();
        let mut rx = hub.subscribe();
        {
            let guard = hub.begin("conv-1");
            assert_eq!(hub.snapshot("conv-1").unwrap().phase, LiveReplyPhase::Thinking);
            guard.append_delta("一半");
            assert_eq!(hub.snapshot("conv-1").unwrap().phase, LiveReplyPhase::Streaming);
            // Dropped without calling complete/fail/clear
        }
        assert!(hub.snapshot("conv-1").is_none());
        let mut saw_error = false;
        while let Ok(ev) = rx.try_recv() {
            if matches!(ev, LiveReplyEvent::Error { .. }) {
                saw_error = true;
            }
        }
        assert!(saw_error, "dropping an unfinished guard must notify subscribers");
    }

    #[test]
    fn strips_nested_deepseek_dsml_and_other_leaked_tool_markup() {
        let sample = r#"<｜DSML｜ calls>
<｜DSML｜ invoke name="web_fetch">
<｜DSML｜ parameter name="max_chars" string="false">1000</｜DSML｜ parameter>
<｜DSML｜ parameter name="url" string="true">https://api.openalex.org/works</｜DSML｜ parameter>
</｜DSML｜ invoke>
</｜DSML｜ calls>"#;
        assert_eq!(strip_leaked_tool_markup(sample), (String::new(), true));

        let mixed = format!("我先帮你查一下\n{sample}\n查不到这篇论文。");
        assert_eq!(
            strip_leaked_tool_markup(&mixed),
            ("我先帮你查一下\n\n查不到这篇论文。".to_string(), true)
        );

        // Normal angle brackets / code stay untouched.
        assert_eq!(
            strip_leaked_tool_markup("比较 a < b && b > c 以及 <code>hi</code>"),
            ("比较 a < b && b > c 以及 <code>hi</code>".to_string(), false)
        );

        // Streaming filter suppresses char-by-char DSML chunks cleanly.
        let mut filter = StreamLeakFilter::new();
        let mut streamed = String::new();
        for ch in mixed.chars() {
            let mut buf = [0u8; 4];
            streamed.push_str(&filter.push(ch.encode_utf8(&mut buf)));
        }
        streamed.push_str(&filter.finish());
        assert!(filter.had_leak());
        assert!(!streamed.contains("DSML"));
        assert!(streamed.contains("我先帮你查一下"));
        assert!(streamed.contains("查不到这篇论文。"));
    }
}
