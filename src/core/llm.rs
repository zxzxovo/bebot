use std::collections::VecDeque;
use std::pin::Pin;

use async_trait::async_trait;
use futures_util::{Stream, StreamExt};
use serde_json::{Value, json};

use crate::db::ProviderRecord;
use crate::error::{AppError, AppResult};
use crate::types::ModelRole;

#[derive(Debug, Clone)]
pub struct ToolSpec { pub name: String, pub description: String, pub parameters: Value }

#[derive(Debug, Clone)]
pub struct LlmToolCall { pub id: String, pub name: String, pub arguments: Value }

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TurnImage { pub mime_type: String, pub data_base64: String }

impl TurnImage {
    pub fn data_url(&self) -> String { format!("data:{};base64,{}", self.mime_type, self.data_base64) }
}

#[derive(Debug, Clone)]
pub struct ChatTurn {
    pub role: String, // "user" | "assistant" | "tool"
    pub content: String,
    pub images: Vec<TurnImage>,
    pub tool_calls: Vec<LlmToolCall>,
    pub tool_call_id: Option<String>,
}

impl ChatTurn {
    pub fn text(role: impl Into<String>, content: impl Into<String>) -> Self { Self::with_images(role, content, Vec::new()) }
    pub fn with_images(role: impl Into<String>, content: impl Into<String>, images: Vec<TurnImage>) -> Self {
        Self { role: role.into(), content: content.into(), images, tool_calls: Vec::new(), tool_call_id: None }
    }
    pub fn assistant_tool_calls(content: impl Into<String>, tool_calls: Vec<LlmToolCall>) -> Self {
        Self { tool_calls, ..Self::text("assistant", content) }
    }
    pub fn tool_result(tool_call_id: impl Into<String>, content: impl Into<String>) -> Self {
        Self { tool_call_id: Some(tool_call_id.into()), ..Self::text("tool", content) }
    }
}

#[derive(Debug, Clone)]
pub struct LlmRequest {
    pub role: ModelRole,
    pub system_prompt: String,
    pub messages: Vec<ChatTurn>,
    pub tools: Vec<ToolSpec>,
}

#[derive(Debug, Clone)]
pub enum LlmStreamEvent { TextDelta(String), ToolCalls(Vec<LlmToolCall>) }

#[derive(Debug, Clone, Default)]
pub struct LlmTurnOutput { pub text: String, pub tool_calls: Vec<LlmToolCall> }

#[derive(Debug, Clone)]
pub struct GeneratedImage { pub bytes: Vec<u8>, pub mime_type: String, pub revised_prompt: Option<String> }

pub type LlmStream = Pin<Box<dyn Stream<Item = AppResult<LlmStreamEvent>> + Send>>;

#[async_trait]
pub trait LlmGateway: Send + Sync {
    async fn chat_stream(&self, _req: LlmRequest) -> AppResult<LlmStream> { Err(AppError::BadRequest("not used".into())) }
    async fn chat_complete(&self, _req: LlmRequest) -> AppResult<String> { Err(AppError::BadRequest("not used".into())) }
    async fn chat_complete_turn(&self, _req: LlmRequest) -> AppResult<LlmTurnOutput> { Err(AppError::BadRequest("not used".into())) }
    fn prefers_inbound_stream(&self) -> bool { false }
    async fn complete_smart_gate(&self, _system_prompt: &str, _group_context: String) -> AppResult<Option<LlmTurnOutput>> { Ok(None) }
    async fn generate_image(&self, _prompt: &str, _size: Option<&str>) -> AppResult<GeneratedImage> { Err(AppError::BadRequest("not used".into())) }
    async fn test_provider(&self, _provider: &ProviderRecord) -> AppResult<String> { Ok("ok".into()) }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SseFrame { pub event: Option<String>, pub data: String }

/// Byte-level SSE decoder shared by every protocol adapter.
#[derive(Debug, Default)]
pub struct SseDecoder { buf: Vec<u8>, event: Option<String>, data: Vec<String> }

impl SseDecoder {
    pub fn new() -> Self { Self::default() }

    pub fn push(&mut self, chunk: &[u8]) -> AppResult<Vec<SseFrame>> {
        self.buf.extend_from_slice(chunk);
        self.drain(false)
    }

    pub fn finish(&mut self) -> AppResult<Vec<SseFrame>> {
        let mut frames = self.drain(true)?;
        if !self.buf.is_empty() {
            let line = std::mem::take(&mut self.buf);
            self.handle_line(&line, &mut frames)?;
        }
        if let Some(frame) = self.take_frame() { frames.push(frame); }
        Ok(frames)
    }

    fn drain(&mut self, eof: bool) -> AppResult<Vec<SseFrame>> {
        let mut frames = Vec::new();
        while let Some((end, term)) = self.line_end(eof) {
            let line = self.buf[..end].to_vec();
            self.buf.drain(..end + term);
            self.handle_line(&line, &mut frames)?;
        }
        Ok(frames)
    }

    fn line_end(&self, eof: bool) -> Option<(usize, usize)> {
        for (i, &byte) in self.buf.iter().enumerate() {
            match byte {
                b'\n' => return Some((i, 1)),
                b'\r' => return match self.buf.get(i + 1) {
                    Some(b'\n') => Some((i, 2)),
                    Some(_) => Some((i, 1)),
                    None if eof => Some((i, 1)),
                    None => None,
                },
                _ => {}
            }
        }
        None
    }

    fn handle_line(&mut self, raw: &[u8], frames: &mut Vec<SseFrame>) -> AppResult<()> {
        let line = std::str::from_utf8(raw).map_err(|err| AppError::Upstream(format!("SSE 数据包含无效 UTF-8：{err}")))?;
        if line.is_empty() {
            if let Some(frame) = self.take_frame() { frames.push(frame); }
            return Ok(());
        }
        if line.starts_with(':') { return Ok(()); }
        let (field, value) = line.split_once(':').map_or((line, ""), |(f, v)| (f, v.strip_prefix(' ').unwrap_or(v)));
        match field {
            "data" => self.data.push(value.into()),
            "event" => self.event = Some(value.into()),
            _ => {}
        }
        Ok(())
    }

    fn take_frame(&mut self) -> Option<SseFrame> {
        let event = self.event.take();
        (!self.data.is_empty()).then(|| SseFrame { event, data: std::mem::take(&mut self.data).join("\n") })
    }
}

/// Drives one [`SseDecoder`] over a byte stream and yields frames one at a time.
pub struct SsePump<S> { stream: S, decoder: SseDecoder, queued: VecDeque<SseFrame>, ended: bool }

impl<S, B, E> SsePump<S>
where
    S: Stream<Item = Result<B, E>> + Unpin,
    B: AsRef<[u8]>,
    E: std::fmt::Display,
{
    pub fn new(stream: S) -> Self {
        Self { stream, decoder: SseDecoder::new(), queued: VecDeque::new(), ended: false }
    }

    pub async fn next_frame(&mut self) -> Option<AppResult<SseFrame>> {
        loop {
            if let Some(frame) = self.queued.pop_front() { return Some(Ok(frame)); }
            if self.ended { return None; }
            let res = match self.stream.next().await {
                Some(Ok(chunk)) => self.decoder.push(chunk.as_ref()),
                Some(Err(err)) => { self.ended = true; return Some(Err(AppError::Upstream(err.to_string()))); }
                None => { self.ended = true; self.decoder.finish() }
            };
            match res {
                Ok(frames) => self.queued.extend(frames),
                Err(err) => { self.ended = true; return Some(Err(err)); }
            }
        }
    }
}

pub fn parse_tool_arguments(raw: &str) -> AppResult<Value> {
    if raw.trim().is_empty() { return Ok(json!({})); }
    let value: Value = serde_json::from_str(raw).map_err(|err| AppError::Upstream(format!("工具参数不是有效的 JSON：{err}")))?;
    if !value.is_object() { return Err(AppError::Upstream("工具参数必须是 JSON 对象".into())); }
    Ok(value)
}

/// Accumulates one streamed tool call; terminal arguments override streamed deltas.
#[derive(Debug, Default)]
pub struct PendingToolCall {
    pub id: String,
    pub name: String,
    delta_arguments: String,
    final_arguments: Option<String>,
    saw_arguments: bool,
}

impl PendingToolCall {
    pub fn new(id: impl Into<String>, name: impl Into<String>) -> Self {
        Self { id: id.into(), name: name.into(), ..Self::default() }
    }
    pub fn push_arguments(&mut self, part: &str) { self.saw_arguments = true; self.delta_arguments.push_str(part); }
    pub fn mark_arguments_present(&mut self) { self.saw_arguments = true; }
    pub fn set_final_arguments(&mut self, raw: &str) { self.saw_arguments = true; self.final_arguments = Some(raw.into()); }

    pub fn finish(self, fallback_id: impl Into<String>) -> AppResult<LlmToolCall> {
        let name = self.name.trim().to_string();
        if name.is_empty() { return Err(AppError::Upstream("模型返回的工具调用缺少名称".into())); }
        if !self.saw_arguments { return Err(AppError::Upstream(format!("工具调用 {name} 缺少参数"))); }
        let arguments = parse_tool_arguments(self.final_arguments.as_deref().unwrap_or(&self.delta_arguments))?;
        let id = if self.id.trim().is_empty() { fallback_id.into() } else { self.id.trim().to_string() };
        Ok(LlmToolCall { id, name, arguments })
    }
}

#[cfg(test)]
pub mod test_support {
    use std::sync::Arc;
    use std::time::Duration;
    use futures_util::StreamExt;
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    use tokio::net::TcpListener;
    use tokio::sync::Mutex;

    use crate::core::llm::{ChatTurn, LlmRequest, LlmStream, LlmStreamEvent, LlmToolCall, ToolSpec};
    use crate::db::ProviderRecord;
    use crate::types::{ModelRole, ProviderProtocol};

    #[derive(Debug, Clone, Copy)]
    enum MockBodyEnd { Complete, Disconnect, Open }

    #[derive(Debug, Clone)]
    pub struct MockResponse {
        pub status: u16,
        pub content_type: String,
        pub chunks: Vec<Vec<u8>>,
        pub chunk_delay: Duration,
        body_end: MockBodyEnd,
    }

    impl MockResponse {
        fn build(status: u16, content_type: &str, chunks: Vec<Vec<u8>>, delay_ms: u64) -> Self {
            Self { status, content_type: content_type.into(), chunks, chunk_delay: Duration::from_millis(delay_ms), body_end: MockBodyEnd::Complete }
        }
        pub fn sse(chunks: &[&str]) -> Self { Self::sse_bytes(chunks.iter().map(|c| c.as_bytes().to_vec()).collect()) }
        pub fn sse_bytes(chunks: Vec<Vec<u8>>) -> Self { Self::build(200, "text/event-stream", chunks, 1) }
        pub fn json(body: &serde_json::Value) -> Self { Self::build(200, "application/json", vec![body.to_string().into_bytes()], 0) }
        pub fn text(status: u16, body: &str) -> Self { Self::build(status, "application/json", vec![body.as_bytes().to_vec()], 0) }
        pub fn keep_open(mut self) -> Self { self.body_end = MockBodyEnd::Open; self }
        pub fn disconnect(mut self) -> Self { self.body_end = MockBodyEnd::Disconnect; self }
    }

    pub struct MockServer { base_url: String, requests: Arc<Mutex<Vec<String>>>, task: tokio::task::JoinHandle<()> }

    impl MockServer {
        pub async fn start(responses: Vec<MockResponse>) -> Self {
            let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
            let addr = listener.local_addr().unwrap();
            let requests = Arc::new(Mutex::new(Vec::new()));
            let recorded = requests.clone();
            let task = tokio::spawn(async move {
                let mut idx = 0usize;
                while let Ok((mut socket, _)) = listener.accept().await {
                    let resp = responses.get(idx).or_else(|| responses.last()).cloned()
                        .unwrap_or_else(|| MockResponse::text(500, "no scripted response"));
                    idx += 1;
                    let recorded = recorded.clone();
                    tokio::spawn(async move {
                        if let Some(body) = read_request_body(&mut socket).await { recorded.lock().await.push(body); }
                        let _ = write_response(&mut socket, &resp).await;
                    });
                }
            });
            Self { base_url: format!("http://{addr}"), requests, task }
        }

        pub async fn request_bodies(&self) -> Vec<String> { self.requests.lock().await.clone() }

        pub fn provider(&self, protocol: ProviderProtocol) -> ProviderRecord {
            ProviderRecord {
                id: "prov-mock".into(), name: "mock".into(), protocol, base_url: self.base_url.clone(),
                api_key: "test-key".into(), status: "verified".into(), models: vec!["mock-model".into()], model_configs: Vec::new(),
            }
        }
    }

    impl Drop for MockServer { fn drop(&mut self) { self.task.abort(); } }

    async fn read_request_body(socket: &mut tokio::net::TcpStream) -> Option<String> {
        let (mut buf, mut tmp) = (Vec::new(), [0u8; 1024]);
        let header_end = loop {
            if let Some(pos) = buf.windows(4).position(|w| w == b"\r\n\r\n") { break pos + 4; }
            let n = socket.read(&mut tmp).await.ok()?;
            if n == 0 { return None; }
            buf.extend_from_slice(&tmp[..n]);
        };
        let len = String::from_utf8_lossy(&buf[..header_end]).to_lowercase().lines()
            .find_map(|l| l.strip_prefix("content-length:")).and_then(|v| v.trim().parse::<usize>().ok()).unwrap_or(0);
        while buf.len() < header_end + len {
            let n = socket.read(&mut tmp).await.ok()?;
            if n == 0 { break; }
            buf.extend_from_slice(&tmp[..n]);
        }
        String::from_utf8(buf[header_end..].to_vec()).ok()
    }

    async fn write_response(socket: &mut tokio::net::TcpStream, r: &MockResponse) -> std::io::Result<()> {
        let head = format!(
            "HTTP/1.1 {} {}\r\ncontent-type: {}\r\ntransfer-encoding: chunked\r\nconnection: close\r\n\r\n",
            r.status, if r.status == 200 { "OK" } else { "ERROR" }, r.content_type
        );
        socket.write_all(head.as_bytes()).await?;
        for chunk in &r.chunks {
            if !r.chunk_delay.is_zero() { tokio::time::sleep(r.chunk_delay).await; }
            let mut frame = format!("{:x}\r\n", chunk.len()).into_bytes();
            frame.extend_from_slice(chunk);
            frame.extend_from_slice(b"\r\n");
            socket.write_all(&frame).await?;
            socket.flush().await?;
        }
        match r.body_end {
            MockBodyEnd::Complete => socket.write_all(b"0\r\n\r\n").await?,
            MockBodyEnd::Disconnect => {}
            MockBodyEnd::Open => { let mut b = [0u8; 1]; socket.read_exact(&mut b).await?; }
        }
        socket.shutdown().await
    }

    #[derive(Debug, Default)]
    pub struct StreamOutcome { pub text: String, pub tool_calls: Vec<LlmToolCall>, pub error: Option<String> }

    pub async fn collect_stream(mut stream: LlmStream) -> StreamOutcome {
        let mut out = StreamOutcome::default();
        while let Some(ev) = stream.next().await {
            match ev {
                Ok(LlmStreamEvent::TextDelta(d)) => out.text.push_str(&d),
                Ok(LlmStreamEvent::ToolCalls(c)) => out.tool_calls.extend(c),
                Err(err) => { out.error = Some(err.to_string()); break; }
            }
        }
        out
    }

    pub fn tool_spec(name: &str) -> ToolSpec {
        ToolSpec { name: name.into(), description: "test tool".into(), parameters: serde_json::json!({ "type": "object", "properties": { "query": { "type": "string" } } }) }
    }
    pub fn chat_request(content: &str) -> LlmRequest {
        LlmRequest { role: ModelRole::Chat, system_prompt: "sys".into(), messages: vec![ChatTurn::text("user", content)], tools: vec![tool_spec("web_search")] }
    }
    pub fn bytes_split(payload: &str, at: usize) -> Vec<Vec<u8>> { let b = payload.as_bytes(); vec![b[..at].to_vec(), b[at..].to_vec()] }
    pub fn byte_chunks(payload: &str) -> Vec<Vec<u8>> { payload.as_bytes().iter().map(|b| vec![*b]).collect() }
}

#[cfg(test)]
mod tests {
    use super::*;
    type ChunkResult = Result<Vec<u8>, std::io::Error>;

    fn decode_all(chunks: &[&[u8]]) -> AppResult<Vec<SseFrame>> {
        let (mut d, mut frames) = (SseDecoder::new(), Vec::new());
        for c in chunks { frames.extend(d.push(c)?); }
        frames.extend(d.finish()?);
        Ok(frames)
    }
    fn data_of(frames: &[SseFrame]) -> Vec<&str> { frames.iter().map(|f| f.data.as_str()).collect() }

    #[test]
    fn decoder_handles_crlf_cr_lf_comments_and_multiline_data() {
        let body = ": keep-alive comment\r\nevent: message\r\ndata: line one\r\ndata: line two\r\n\r\ndata: second\r\rdata: third\n\n";
        let frames = decode_all(&[body.as_bytes()]).unwrap();
        assert_eq!(data_of(&frames), vec!["line one\nline two", "second", "third"]);
        assert_eq!((frames[0].event.as_deref(), frames[1].event.as_deref()), (Some("message"), None));
    }

    #[test]
    fn decoder_waits_for_the_rest_of_a_split_line_and_dispatches_on_blank_line() {
        let chunks: Vec<&[u8]> = "data: 你好\r\n\r\n".as_bytes().chunks(1).collect();
        assert_eq!(data_of(&decode_all(&chunks).unwrap()), vec!["你好"]);
    }

    #[test]
    fn decoder_joins_data_only_at_the_blank_line() {
        let mut d = SseDecoder::new();
        assert!(d.push(b"data: one\n").unwrap().is_empty() && d.push(b"data: two\n").unwrap().is_empty());
        assert_eq!(data_of(&d.push(b"\n").unwrap()), vec!["one\ntwo"]);
    }

    #[test]
    fn decoder_flushes_final_line_without_trailing_newline_on_finish() {
        assert_eq!(data_of(&decode_all(&[b"data: tail"]).unwrap()), vec!["tail"]);
    }

    #[test]
    fn decoder_rejects_invalid_utf8_instead_of_replacement_characters() {
        let err = decode_all(&[b"data: \xff\n\n"]).unwrap_err();
        assert!(err.to_string().contains("UTF-8"), "{err}");
    }

    #[tokio::test]
    async fn pump_hands_out_frames_in_order_and_flushes_the_tail() {
        let chunks: Vec<ChunkResult> = vec![Ok(b"data: one\n".to_vec()), Ok(b"data: two\n\n".to_vec()), Ok(b"data: tail".to_vec())];
        let mut pump = SsePump::new(futures_util::stream::iter(chunks));
        let mut data = Vec::new();
        while let Some(frame) = pump.next_frame().await { data.push(frame.unwrap().data); }
        assert_eq!(data, vec!["one\ntwo", "tail"]);
        assert!(pump.next_frame().await.is_none(), "a finished pump keeps returning nothing");
    }

    #[tokio::test]
    async fn pump_reports_a_stream_error_and_reads_no_further() {
        let chunks: Vec<ChunkResult> = vec![
            Ok(b"data: one\n\n".to_vec()),
            Err(std::io::Error::new(std::io::ErrorKind::ConnectionReset, "connection reset")),
            Ok(b"data: never\n\n".to_vec()),
        ];
        let mut pump = SsePump::new(futures_util::stream::iter(chunks));
        assert_eq!(pump.next_frame().await.unwrap().unwrap().data, "one");
        let err = pump.next_frame().await.unwrap().unwrap_err();
        assert!(err.to_string().contains("connection reset"), "{err}");
        assert!(pump.next_frame().await.is_none(), "the chunk after a failed one is never read");
    }

    #[tokio::test]
    async fn pump_surfaces_a_decoding_error_from_a_chunk() {
        let chunks: Vec<ChunkResult> = vec![Ok(b"data: \xff\n\n".to_vec())];
        let mut pump = SsePump::new(futures_util::stream::iter(chunks));
        let err = pump.next_frame().await.unwrap().unwrap_err();
        assert!(err.to_string().contains("UTF-8"), "{err}");
        assert!(pump.next_frame().await.is_none());
    }

    #[test]
    fn pending_tool_call_distinguishes_empty_missing_invalid_and_final_arguments() {
        let mut empty = PendingToolCall::new("call_1", "get_time");
        empty.mark_arguments_present();
        assert_eq!(empty.finish("call_0").unwrap().arguments, json!({}));

        let mut present_empty = PendingToolCall::new("call_1", "get_time");
        present_empty.push_arguments("");
        assert_eq!(present_empty.finish("call_0").unwrap().arguments, json!({}));

        for (name, arg) in [("get_time", None), ("web_search", Some("{\"query\":")), ("web_search", Some("[1,2]")), ("  ", None)] {
            let mut call = PendingToolCall::new("call_1", name);
            if let Some(a) = arg { call.push_arguments(a); }
            assert!(call.finish("call_0").is_err());
        }

        let mut reconciled = PendingToolCall::new("call_1", "web_search");
        reconciled.push_arguments("{\"query\":\"深");
        reconciled.set_final_arguments("{\"query\":\"深圳天气\"}");
        let call = reconciled.finish("call_0").unwrap();
        assert_eq!((call.id.as_str(), call.arguments), ("call_1", json!({"query": "深圳天气"})));
    }
}
