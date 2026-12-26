use std::collections::HashMap;
use std::sync::{Arc, Mutex};

use tokio::sync::broadcast;
use uuid::Uuid;

use crate::types::{ChatMessageDto, LiveReplyPhase, LiveReplySnapshotDto, StreamToolEvent};

const BROADCAST_CAPACITY: usize = 256;

#[derive(Debug, Clone)]
pub enum LiveReplyEvent {
    Snapshot(LiveReplySnapshotDto),
    Delta { conversation_id: String, run_id: String, delta: String },
    Tool { conversation_id: String, run_id: String, tool: StreamToolEvent },
    Message { conversation_id: String, message: ChatMessageDto },
    Done { conversation_id: String, run_id: String, message: ChatMessageDto },
    Error { conversation_id: String, run_id: String, error: String },
    Cleared { conversation_id: String, run_id: String },
}

impl LiveReplyEvent {
    pub fn conversation_id(&self) -> &str {
        match self {
            Self::Snapshot(s) => &s.conversation_id,
            Self::Delta { conversation_id, .. } | Self::Tool { conversation_id, .. }
            | Self::Message { conversation_id, .. } | Self::Done { conversation_id, .. }
            | Self::Error { conversation_id, .. } | Self::Cleared { conversation_id, .. } => conversation_id,
        }
    }
}

/// Lightweight per-conversation tracker for active in-flight bot replies (QQ / Telegram).
#[derive(Clone)]
pub struct LiveReplyHub {
    active: Arc<Mutex<HashMap<String, LiveReplySnapshotDto>>>,
    tx: broadcast::Sender<LiveReplyEvent>,
}

impl Default for LiveReplyHub { fn default() -> Self { Self::new() } }

impl LiveReplyHub {
    pub fn new() -> Self {
        let (tx, _) = broadcast::channel(BROADCAST_CAPACITY);
        Self { active: Arc::new(Mutex::new(HashMap::new())), tx }
    }

    pub fn subscribe(&self) -> broadcast::Receiver<LiveReplyEvent> { self.tx.subscribe() }

    pub fn snapshot(&self, conversation_id: &str) -> Option<LiveReplySnapshotDto> {
        self.active.lock().ok().and_then(|m| m.get(conversation_id).cloned())
    }

    pub fn publish_message(&self, conversation_id: &str, message: &ChatMessageDto) {
        let _ = self.tx.send(LiveReplyEvent::Message { conversation_id: conversation_id.into(), message: message.clone() });
    }

    pub fn begin(&self, conversation_id: &str) -> LiveReplyGuard {
        let run_id = format!("live-{}", Uuid::new_v4().simple());
        let snapshot = LiveReplySnapshotDto {
            conversation_id: conversation_id.into(), run_id: run_id.clone(),
            phase: LiveReplyPhase::Thinking, text: String::new(), tools: Vec::new(), error: None,
        };
        if let Ok(mut map) = self.active.lock() { map.insert(conversation_id.into(), snapshot.clone()); }
        let _ = self.tx.send(LiveReplyEvent::Snapshot(snapshot));
        LiveReplyGuard { hub: self.clone(), conversation_id: conversation_id.into(), run_id, finished: false }
    }

    fn remove_if_current(&self, conversation_id: &str, run_id: &str) -> bool {
        if let Ok(mut map) = self.active.lock() && map.get(conversation_id).is_some_and(|e| e.run_id == run_id) {
            map.remove(conversation_id);
            return true;
        }
        false
    }
}

fn merge_tool_event(tools: &mut Vec<StreamToolEvent>, ev: StreamToolEvent) {
    if ev.status != "running"
        && let Some(slot) = tools.iter_mut().rev().find(|i| i.tool_name == ev.tool_name && i.status == "running")
    {
        *slot = ev;
    } else {
        tools.push(ev);
    }
}

/// RAII guard for one active inbound bot reply; cleans up and broadcasts an error if dropped early.
pub struct LiveReplyGuard { hub: LiveReplyHub, conversation_id: String, run_id: String, finished: bool }

impl LiveReplyGuard {
    fn ids(&self) -> (String, String) { (self.conversation_id.clone(), self.run_id.clone()) }

    fn update_active(&self, f: impl FnOnce(&mut LiveReplySnapshotDto)) {
        if let Ok(mut map) = self.hub.active.lock()
            && let Some(entry) = map.get_mut(&self.conversation_id)
            && entry.run_id == self.run_id
        {
            f(entry);
        }
    }

    fn finish(mut self, event: LiveReplyEvent) {
        self.finished = true;
        self.hub.remove_if_current(&self.conversation_id, &self.run_id);
        let _ = self.hub.tx.send(event);
    }

    pub fn append_delta(&self, delta: &str) {
        if delta.is_empty() { return; }
        self.update_active(|e| { e.phase = LiveReplyPhase::Streaming; e.text.push_str(delta); });
        let (conversation_id, run_id) = self.ids();
        let _ = self.hub.tx.send(LiveReplyEvent::Delta { conversation_id, run_id, delta: delta.into() });
    }

    pub fn push_tool(&self, tool: StreamToolEvent) {
        self.update_active(|e| merge_tool_event(&mut e.tools, tool.clone()));
        let (conversation_id, run_id) = self.ids();
        let _ = self.hub.tx.send(LiveReplyEvent::Tool { conversation_id, run_id, tool });
    }

    pub fn complete(self, message: &ChatMessageDto) {
        let (conversation_id, run_id) = self.ids();
        self.finish(LiveReplyEvent::Done { conversation_id, run_id, message: message.clone() });
    }

    pub fn fail(self, error: impl Into<String>) {
        let (conversation_id, run_id) = self.ids();
        self.finish(LiveReplyEvent::Error { conversation_id, run_id, error: error.into() });
    }

    pub fn clear(self) {
        let (conversation_id, run_id) = self.ids();
        self.finish(LiveReplyEvent::Cleared { conversation_id, run_id });
    }
}

impl Drop for LiveReplyGuard {
    fn drop(&mut self) {
        if !self.finished && self.hub.remove_if_current(&self.conversation_id, &self.run_id) {
            let (conversation_id, run_id) = self.ids();
            let _ = self.hub.tx.send(LiveReplyEvent::Error { conversation_id, run_id, error: "回复生成已中断".into() });
        }
    }
}

/// Filters out an optional leading `[[reply]]` or `[[plain]]` directive while streaming.
pub struct LiveDirectiveFilter { state: FilterState }

enum FilterState { Pending(String), StrippingLeadingSpace, Streaming }

impl Default for LiveDirectiveFilter { fn default() -> Self { Self::new() } }

impl LiveDirectiveFilter {
    pub fn new() -> Self { Self { state: FilterState::Pending(String::new()) } }

    pub fn push(&mut self, chunk: &str) -> String {
        if chunk.is_empty() { return String::new(); }
        match &mut self.state {
            FilterState::Streaming => chunk.into(),
            FilterState::StrippingLeadingSpace => {
                let trimmed = chunk.trim_start();
                if trimmed.is_empty() { String::new() } else { self.state = FilterState::Streaming; trimmed.into() }
            }
            FilterState::Pending(buf) => {
                buf.push_str(chunk);
                let trimmed = buf.trim_start();
                if trimmed.is_empty() { return String::new(); }
                for tag in ["[[reply]]", "[[plain]]"] {
                    if trimmed.get(..tag.len()).is_some_and(|p| p.eq_ignore_ascii_case(tag)) {
                        let rest = trimmed[tag.len()..].trim_start().to_string();
                        self.state = if rest.is_empty() { FilterState::StrippingLeadingSpace } else { FilterState::Streaming };
                        return rest;
                    }
                    if tag.len() > trimmed.len() && tag.get(..trimmed.len()).is_some_and(|p| p.eq_ignore_ascii_case(trimmed)) {
                        return String::new();
                    }
                }
                let flushed = std::mem::take(buf);
                self.state = FilterState::Streaming;
                flushed
            }
        }
    }

    pub fn finish(&mut self) -> String {
        if let FilterState::Pending(buf) = &mut self.state {
            let out = std::mem::take(buf);
            self.state = FilterState::Streaming;
            return out;
        }
        String::new()
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum LeakKind { DsmlFullwidth, DsmlAscii, ToolCallsSection, ToolCallXml }

impl LeakKind {
    fn dsml_pats(self) -> Option<(&'static str, &'static str)> {
        match self {
            Self::DsmlFullwidth => Some(("<｜DSML｜", "</｜DSML｜")),
            Self::DsmlAscii => Some(("<|DSML|", "</|DSML|")),
            _ => None,
        }
    }

    fn end_marker(self) -> Option<&'static str> {
        match self {
            Self::ToolCallsSection => Some("<|tool_calls_section_end|>"),
            Self::ToolCallXml => Some("</tool_call>"),
            _ => None,
        }
    }
}

const LEAK_OPEN_MARKERS: [(&str, LeakKind); 4] = [
    ("<｜DSML｜", LeakKind::DsmlFullwidth),
    ("<|DSML|", LeakKind::DsmlAscii),
    ("<|tool_calls_section_begin|>", LeakKind::ToolCallsSection),
    ("<tool_call>", LeakKind::ToolCallXml),
];

fn match_leak_open(slice: &str) -> Option<(LeakKind, usize)> {
    if let Some((m, k)) = LEAK_OPEN_MARKERS.iter().find(|(m, _)| slice.starts_with(m)) {
        return Some((*k, m.len()));
    }
    slice.strip_prefix("<tool_call").filter(|r| r.starts_with(|c: char| c.is_ascii_whitespace()))
        .map(|_| (LeakKind::ToolCallXml, "<tool_call".len()))
}

fn find_tag_end(slice: &str) -> Option<usize> { slice.find('>').map(|p| p + 1) }

fn match_dsml<'a>(s: &str, open: &'a str, close: &'a str) -> Option<(&'a str, isize)> {
    if s.starts_with(open) { Some((open, 1)) } else if s.starts_with(close) { Some((close, -1)) } else { None }
}

fn consume_leaked_block(slice: &str, kind: LeakKind, open_len: usize) -> usize {
    if let Some((open_pat, close_pat)) = kind.dsml_pats() {
        let Some(end) = find_tag_end(&slice[open_len..]) else { return slice.len(); };
        let (mut pos, mut depth) = (open_len + end, 1usize);
        while pos < slice.len() && depth > 0 {
            let rem = &slice[pos..];
            if let Some((pat, delta)) = match_dsml(rem, open_pat, close_pat) {
                depth = depth.saturating_add_signed(delta);
                let Some(end) = find_tag_end(&rem[pat.len()..]) else { return slice.len(); };
                pos += pat.len() + end;
            } else {
                pos += rem.chars().next().map(char::len_utf8).unwrap_or(1);
            }
        }
        return pos;
    }
    let end = kind.end_marker().expect("non-DSML leak has end marker");
    slice[open_len..].find(end).map_or(slice.len(), |rel| open_len + rel + end.len())
}

/// Strip leaked model-internal tool-call markup from assistant output. Returns `(cleaned, had_leak)`.
pub fn strip_leaked_tool_markup(raw: &str) -> (String, bool) {
    if !raw.contains('<') { return (raw.into(), false); }
    let (mut out, mut had_leak, mut idx) = (String::with_capacity(raw.len()), false, 0usize);
    while idx < raw.len() {
        let rest = &raw[idx..];
        if let Some((kind, open_len)) = match_leak_open(rest) {
            had_leak = true;
            idx += consume_leaked_block(rest, kind, open_len);
        } else {
            let ch = rest.chars().next().unwrap();
            out.push(ch);
            idx += ch.len_utf8();
        }
    }
    if !had_leak { return (raw.into(), false); }
    let (mut collapsed, mut nl) = (String::with_capacity(out.len()), 0usize);
    for ch in out.trim().chars() {
        nl = if ch == '\n' { nl + 1 } else { 0 };
        if nl <= 2 { collapsed.push(ch); }
    }
    (collapsed.trim().into(), true)
}

fn could_start_leak_marker(suffix: &str) -> bool {
    !suffix.is_empty() && (LEAK_OPEN_MARKERS.iter().any(|(m, _)| m.starts_with(suffix)) || "<tool_call ".starts_with(suffix))
}

/// Streaming filter suppressing leaked tool-call markup in real time.
#[derive(Default)]
pub struct StreamLeakFilter { pending: String, active_leak: Option<(LeakKind, usize)>, had_leak: bool }

impl StreamLeakFilter {
    pub fn new() -> Self { Self::default() }
    pub fn had_leak(&self) -> bool { self.had_leak }
    pub fn finish(&mut self) -> String { self.drain(true) }

    pub fn push(&mut self, chunk: &str) -> String {
        if chunk.is_empty() { return String::new(); }
        self.pending.push_str(chunk);
        self.drain(false)
    }

    fn drain(&mut self, eof: bool) -> String {
        let mut out = String::new();
        while !self.pending.is_empty() {
            if let Some((kind, depth)) = self.active_leak {
                if let Some((open_pat, close_pat)) = kind.dsml_pats() {
                    if depth == 0 { self.active_leak = None; continue; }
                    let Some(lt) = self.pending.find('<') else { self.pending.clear(); break; };
                    if lt > 0 { self.pending.drain(..lt); }
                    if let Some((pat, delta)) = match_dsml(&self.pending, open_pat, close_pat) {
                        let Some(end) = find_tag_end(&self.pending[pat.len()..]) else { break; };
                        self.pending.drain(..pat.len() + end);
                        let next = depth.saturating_add_signed(delta);
                        self.active_leak = (next > 0).then_some((kind, next));
                        continue;
                    }
                    if !eof && (open_pat.starts_with(&self.pending) || close_pat.starts_with(&self.pending)) { break; }
                    self.pending.drain(..1);
                    continue;
                }
                let end = kind.end_marker().expect("non-DSML leak has end marker");
                if let Some(pos) = self.pending.find(end) {
                    self.pending.drain(..pos + end.len());
                    self.active_leak = None;
                    continue;
                }
                if eof { self.pending.clear(); }
                else if self.pending.len() > end.len() {
                    let keep = self.pending.len() - end.len();
                    let cut = (keep..self.pending.len()).find(|&i| self.pending.is_char_boundary(i)).unwrap_or(self.pending.len());
                    self.pending.drain(..cut);
                }
                break;
            }
            let Some(lt) = self.pending.find('<') else { out.push_str(&self.pending); self.pending.clear(); break; };
            if lt > 0 { out.push_str(&self.pending[..lt]); self.pending.drain(..lt); }
            if let Some((kind, open_len)) = match_leak_open(&self.pending) {
                self.had_leak = true;
                if kind.dsml_pats().is_some() {
                    let Some(end) = find_tag_end(&self.pending[open_len..]) else { if eof { self.pending.clear(); } break; };
                    self.pending.drain(..open_len + end);
                } else {
                    self.pending.drain(..open_len);
                }
                self.active_leak = Some((kind, 1));
                continue;
            }
            if !eof && could_start_leak_marker(&self.pending) { break; }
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
        let mut f = LiveDirectiveFilter::new();
        let mut out: String = chunks.iter().map(|c| f.push(c)).collect();
        out.push_str(&f.finish());
        out
    }

    #[test]
    fn directive_filter_hides_reply_and_plain_prefixes_across_chunk_splits() {
        for (chunks, expected) in [
            (&["[", "[re", "ply]", "]", " ", "你好", "世界"][..], "你好世界"),
            (&["  [[PLAIN]]", "\n\n", "哈哈确实"], "哈哈确实"),
            (&["直接", "回复"], "直接回复"),
            (&["[测试]", " 普通括号"], "[测试] 普通括号"),
            (&["["], "["),
        ] {
            assert_eq!(run_filter(chunks), expected);
        }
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
        }
        assert!(hub.snapshot("conv-1").is_none());
        let mut saw_error = false;
        while let Ok(ev) = rx.try_recv() { saw_error |= matches!(ev, LiveReplyEvent::Error { .. }); }
        assert!(saw_error, "dropping an unfinished guard must notify subscribers");
    }

    #[test]
    fn strips_nested_deepseek_dsml_and_other_leaked_tool_markup() {
        let sample = concat!(
            "<｜DSML｜ calls>\n<｜DSML｜ invoke name=\"web_fetch\">\n",
            "<｜DSML｜ parameter name=\"max_chars\" string=\"false\">1000</｜DSML｜ parameter>\n",
            "<｜DSML｜ parameter name=\"url\" string=\"true\">https://api.openalex.org/works</｜DSML｜ parameter>\n",
            "</｜DSML｜ invoke>\n</｜DSML｜ calls>"
        );
        assert_eq!(strip_leaked_tool_markup(sample), (String::new(), true));
        let mixed = format!("我先帮你查一下\n{sample}\n查不到这篇论文。");
        assert_eq!(strip_leaked_tool_markup(&mixed), ("我先帮你查一下\n\n查不到这篇论文。".into(), true));
        assert_eq!(strip_leaked_tool_markup("比较 a < b && b > c 以及 <code>hi</code>"), ("比较 a < b && b > c 以及 <code>hi</code>".into(), false));

        let (mut filter, mut streamed) = (StreamLeakFilter::new(), String::new());
        for ch in mixed.chars() {
            let mut buf = [0u8; 4];
            streamed.push_str(&filter.push(ch.encode_utf8(&mut buf)));
        }
        streamed.push_str(&filter.finish());
        assert!(filter.had_leak() && !streamed.contains("DSML") && streamed.contains("我先帮你查一下") && streamed.contains("查不到这篇论文。"));
    }
}
