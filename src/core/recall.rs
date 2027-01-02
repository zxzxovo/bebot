//! Shared, read-only history access. A model never supplies the conversation id.
use std::time::Instant;

use chrono::{DateTime, Local, NaiveDate, NaiveDateTime, TimeZone, Utc};
use serde_json::json;
use tokio::sync::Semaphore;

use super::history::summarize;
use super::llm::LlmGateway;
use super::media::MediaStore;
use super::tool::{ToolContext, ToolOutput, call_dto, truncate_chars};
use super::Brain;
use crate::db::soul::{MAX_HISTORY_SOURCES, RoutineRecord, TOOL_CHAT_HISTORY};
use crate::db::{ConversationRecord, Db};
use crate::error::{AppError, AppResult};
use crate::types::{ChannelKind, ToolCallDto};

pub const SUMMARY_TOOL: &str = "summarize_chat_history";
const MAX_ROWS: usize = 20_000;
// Unlike ordinary chat, a summary can make multiple upstream calls and hold a large transcript.
static SUMMARY_SLOTS: Semaphore = Semaphore::const_new(2);

#[derive(Clone, Copy, Debug)]
pub struct Window {
    pub start: DateTime<Utc>,
    pub end: DateTime<Utc>,
}

fn midnight(day: NaiveDate) -> AppResult<DateTime<Utc>> {
    Local.from_local_datetime(&day.and_time(chrono::NaiveTime::MIN)).earliest()
        .map(|date| date.to_utc())
        .ok_or_else(|| AppError::BadRequest("该日期没有本地零点，请指定带时区的时间".into()))
}

fn parse_time(value: &str) -> AppResult<DateTime<Utc>> {
    let value = value.trim();
    if let Ok(dt) = DateTime::parse_from_rfc3339(value) { return Ok(dt.to_utc()); }
    if let Ok(day) = NaiveDate::parse_from_str(value, "%Y-%m-%d") { return midnight(day); }
    for fmt in ["%Y-%m-%d %H:%M", "%Y-%m-%d %H:%M:%S"] {
        if let Ok(dt) = NaiveDateTime::parse_from_str(value, fmt)
            && let Some(local) = Local.from_local_datetime(&dt).single()
        { return Ok(local.to_utc()); }
    }
    Err(AppError::BadRequest("时间无效或有歧义，请用 YYYY-MM-DD、YYYY-MM-DD HH:MM 或带时区的 RFC3339 时间".into()))
}

impl Window {
    pub fn parse(start: &str, end: &str) -> AppResult<Self> {
        let (start, end) = (parse_time(start)?, parse_time(end)?);
        if start >= end { return Err(AppError::BadRequest("结束时间（不含）须晚于起始时间".into())); }
        Ok(Self { start, end })
    }

    fn yesterday(anchor: DateTime<Utc>) -> AppResult<Self> {
        let day = anchor.with_timezone(&Local).date_naive();
        let previous = day.pred_opt().ok_or_else(|| AppError::BadRequest("昨日日期越界".into()))?;
        Ok(Self { start: midnight(previous)?, end: midnight(day)? })
    }

    pub fn label(self) -> String {
        format!("[{}, {})", self.start.with_timezone(&Local).to_rfc3339(), self.end.with_timezone(&Local).to_rfc3339())
    }
}

fn check_access(db: &Db, conv: &ConversationRecord) -> AppResult<()> {
    if !db.get_tool_setting(TOOL_CHAT_HISTORY)?.enabled {
        return Err(AppError::BadRequest("聊天记录回溯已关闭，未读取记录".into()));
    }
    if conv.channel != ChannelKind::Web {
        let ext = conv.external_id.as_deref().filter(|id| !id.is_empty())
            .ok_or_else(|| AppError::NotFound("历史来源未关联外部会话".into()))?;
        if !db.is_chat_allowed(conv.channel, ext)? || !db.get_chat_policy_for_conversation(
            &conv.id, conv.channel, ext, conv.is_group, &conv.title,
        )?.allow_tools {
            return Err(AppError::BadRequest("来源会话已关闭工具或不允许访问，未读取记录".into()));
        }
    }
    Ok(())
}

pub fn current_source(db: &Db, ctx: &ToolContext) -> AppResult<ConversationRecord> {
    let conv = db.get_conversation(&ctx.conversation_id)?
        .filter(|c| c.channel == ctx.channel && c.is_group == ctx.is_group)
        .ok_or_else(|| AppError::NotFound("历史来源会话不存在".into()))?;
    check_access(db, &conv)?;
    Ok(conv)
}

/// All-or-error: never describe a prefix as a complete day. No digest cursors or memories are written.
pub async fn summarize_sources(
    db: &Db, llm: &dyn LlmGateway, media: &MediaStore, sources: Vec<ConversationRecord>,
    window: Window, focus: &str,
) -> AppResult<ToolOutput> {
    let _slot = SUMMARY_SLOTS.acquire().await.map_err(|_| AppError::Internal("历史总结服务不可用".into()))?;
    let reader = db.clone();
    let count = sources.len();
    let scope = serde_json::to_string(&sources.iter().map(|s| &s.id).collect::<Vec<_>>())?;
    let rows = tokio::task::spawn_blocking(move || {
        let mut rows = Vec::new();
        let mut bytes = 0usize;
        for (n, source) in sources.iter().enumerate() {
            check_access(&reader, source)?;
            let page = reader.history_page(&source.id, window.start, window.end, None, None, None, (MAX_ROWS - rows.len()).max(1))?;
            if rows.len() + page.total > MAX_ROWS || page.rows.len() != page.total {
                return Err(AppError::BadRequest(format!("历史超过单次总结限制（{MAX_ROWS} 条），请缩小范围；未生成部分摘要")));
            }
            for mut row in page.rows {
                if count > 1 {
                    row.sender_name = format!("群{}「{}」/{}", n + 1, truncate_chars(&source.title, 48), row.sender_name);
                }
                bytes += row.content.len() + row.sender_name.len();
                if bytes > 16 * 1024 * 1024 {
                    return Err(AppError::BadRequest("记录过大，请缩小时间范围或减少来源群；未生成部分摘要".into()));
                }
                rows.push(row);
            }
        }
        if count > 1 { rows.sort_unstable_by_key(|r| (r.created_at, r.seq)); }
        Ok(rows)
    }).await.map_err(|_| AppError::Internal("读取历史记录中断".into()))??;
    let total = rows.len();
    let (text, chunks, unread) = if total == 0 {
        (String::new(), 0, 0)
    } else {
        let focus = if count > 1 { format!("区分各群，勿将不同群同名发言人或事件合并。{focus}") } else { focus.to_string() };
        let report = summarize(db, llm, media, &rows, &focus, &scope).await?;
        (report.text, report.chunks, report.unread_images)
    };
    let range = window.label();
    let coverage = format!("{count} 个会话 · {total} 条 · {chunks} 段 · {unread} 张图片未解析");
    Ok(ToolOutput {
        content_for_llm: json!({"range":range, "conversations":count,"messages":total,"chunks":chunks,
            "unread_images":unread, "complete":true, "summary":text}),
        summary: "总结聊天记录".into(), result_snippet: format!("{coverage} · {range}"), media_paths: Vec::new(),
    })
}

impl Brain {
    pub(super) async fn yesterday_context(&self, routine: &RoutineRecord, target: &ConversationRecord, anchor: DateTime<Utc>)
        -> AppResult<(String, ToolCallDto, bool)> {
        let started = Instant::now();
        let window = Window::yesterday(anchor)?;
        let sources = if routine.history_sources.is_empty() {
            vec![target.clone()]
        } else {
            // Only the authenticated admin can configure an explicit list, and only for a Web inbox.
            if target.channel != ChannelKind::Web { return Err(AppError::BadRequest("跨群汇总只能投递到网页会话".into())); }
            let ids = &routine.history_sources;
            if ids.len() > MAX_HISTORY_SOURCES || ids.iter().collect::<std::collections::HashSet<_>>().len() != ids.len() {
                return Err(AppError::BadRequest("来源群重复或数量超限，请重新选择".into()));
            }
            ids.iter().map(|id| {
                self.db.get_conversation(id)?.filter(|c| c.is_group && c.channel != ChannelKind::Web)
                    .ok_or_else(|| AppError::BadRequest("所选来源群不存在或不再是群聊，未生成部分日报".into()))
            }).collect::<AppResult<Vec<_>>>()?
        };
        let output = summarize_sources(&self.db, self.llm.as_ref(), &self.media, sources, window, &routine.prompt).await?;
        let call = call_dto(SUMMARY_TOOL, output.summary, output.result_snippet, started);
        let empty = output.content_for_llm["messages"] == 0;
        let context = if empty {
            format!("{} 没有收到可供总结的聊天记录。", window.start.with_timezone(&Local).format("%Y-%m-%d"))
        } else { output.content_for_llm.to_string() };
        Ok((context, call, empty))
    }
}
