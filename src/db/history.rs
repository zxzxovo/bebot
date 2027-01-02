use std::collections::BinaryHeap;
use std::ops::Range;

use chrono::{DateTime, Datelike, Utc};
use rusqlite::{Connection, params, types::ValueRef};

use super::{Db, parse_json_or_default, query_opt};
use crate::error::{AppError, AppResult};
use crate::types::{AttachmentDto, MessageQuoteDto};

#[derive(Clone, Debug)]
pub struct HistoryRow {
    pub seq: i64,
    pub created_at: DateTime<Utc>,
    pub sender_role: String,
    pub sender_name: String,
    pub content: String,
    pub quote: Option<MessageQuoteDto>,
    pub attachments: Vec<AttachmentDto>,
}

#[derive(Clone, Debug)]
pub struct HistoryPage {
    pub rows: Vec<HistoryRow>,
    pub total: usize,
    pub next: Option<i64>,
}

const FILTERED: &str = "SELECT seq, created_at FROM messages
    WHERE conversation_id = ?1 AND delivery_status IS NOT 'failed'
      AND (?2 IS NULL OR instr(content, ?2) > 0)
      AND (?3 IS NULL OR sender_name = ?3)";

type Key = (DateTime<Utc>, i64);

fn in_window(raw: &str, window: &Range<DateTime<Utc>>) -> Option<DateTime<Utc>> {
    let time = DateTime::parse_from_rfc3339(raw).ok()?.with_timezone(&Utc);
    window.contains(&time).then_some(time)
}

impl Db {
    /// `after` identifies a matching row, not a lower bound on insertion order.
    #[allow(clippy::too_many_arguments)]
    pub fn history_page(
        &self,
        conversation_id: &str,
        start: DateTime<Utc>,
        end: DateTime<Utc>,
        keyword: Option<&str>,
        sender: Option<&str>,
        after: Option<i64>,
        limit: usize,
    ) -> AppResult<HistoryPage> {
        if start >= end {
            return Err(AppError::BadRequest("开始时间必须早于结束时间".into()));
        }
        if !(1..=20_000).contains(&limit) {
            return Err(AppError::BadRequest(
                "历史消息每页条数须为 1 至 20000".into(),
            ));
        }
        let window = start..end;
        self.with_conn(|conn| {
            let tx = conn.unchecked_transaction()?;
            let cursor = if let Some(seq) = after {
                let raw: Option<String> = query_opt(
                    &tx,
                    &format!("{FILTERED} AND seq = ?4"),
                    params![conversation_id, keyword, sender, seq],
                    |r| r.get(1),
                )?;
                let time = raw
                    .as_deref()
                    .and_then(|s| in_window(s, &window))
                    .ok_or_else(|| AppError::BadRequest("历史消息游标无效，请重新查询".into()))?;
                Some((time, seq))
            } else {
                None
            };

            // Keep the (conversation_id, created_at) range scan. Offsets can shift the
            // stored date by one day; text order and SQLite dates both lose precision.
            let lo = start
                .date_naive()
                .pred_opt()
                .filter(|d| d.year() >= 0)
                .map(|d| d.to_string())
                .unwrap_or_default();
            let hi = end
                .date_naive()
                .succ_opt()
                .filter(|d| d.year() <= 9999)
                .map_or_else(|| "~".to_owned(), |d| format!("{d}~"));
            let mut keys = BinaryHeap::new();
            let mut total = 0;
            let mut remaining = 0;
            {
                let mut stmt = tx.prepare_cached(&format!(
                    "{FILTERED} AND created_at >= ?4 AND created_at < ?5"
                ))?;
                let mut matches = stmt.query(params![conversation_id, keyword, sender, lo, hi])?;
                while let Some(row) = matches.next()? {
                    let Some(time) = in_window(&row.get::<_, String>(1)?, &window) else {
                        continue;
                    };
                    let key: Key = (time, row.get(0)?);
                    total += 1;
                    if cursor.is_some_and(|c| key <= c) {
                        continue;
                    }
                    remaining += 1;
                    if keys.len() < limit {
                        keys.push(key);
                    } else if let Some(mut last) = keys.peek_mut()
                        && key < *last
                    {
                        *last = key;
                    }
                }
            }
            let next = keys.peek().filter(|_| remaining > limit).map(|key| key.1);
            let rows = load_rows(&tx, conversation_id, &window, keys.into_sorted_vec())?;
            tx.commit()?;
            Ok(HistoryPage { rows, total, next })
        })
    }
}

fn load_rows(
    conn: &Connection,
    conversation_id: &str,
    window: &Range<DateTime<Utc>>,
    keys: Vec<Key>,
) -> AppResult<Vec<HistoryRow>> {
    let mut stmt = conn.prepare_cached(
        "SELECT sender_role, sender_name, content, reply_to_json, attachments_json
         FROM messages WHERE conversation_id = ?1 AND seq = ?2",
    )?;
    let mut rows = Vec::with_capacity(keys.len());
    let mut budget = 16 * 1024 * 1024usize;
    for (created_at, seq) in keys {
        let mut result = stmt.query(params![conversation_id, seq])?;
        let row = result.next()?.ok_or(rusqlite::Error::QueryReturnedNoRows)?;
        // Account for all text (including JSON) before copying it into Rust strings.
        for i in 0..5 {
            if let ValueRef::Text(bytes) = row.get_ref(i)? {
                budget = budget.checked_sub(bytes.len()).ok_or_else(|| {
                    AppError::BadRequest(
                        "本页历史消息超过 16 MiB，请缩小查询范围或减少每页条数".into(),
                    )
                })?;
            }
        }
        let mut quote: Option<MessageQuoteDto> = parse_json_or_default(
            row.get::<_, Option<String>>(3)?
                .as_deref()
                .unwrap_or_default(),
        );
        // A snapshot may outlive its source or refer to a message outside this window.
        if let Some(q) = &quote {
            let source: Option<String> = query_opt(
                conn,
                "SELECT created_at FROM messages WHERE conversation_id = ?1 AND id = ?2
                 AND delivery_status IS NOT 'failed'",
                params![conversation_id, q.message_id],
                |r| r.get(0),
            )?;
            if source
                .as_deref()
                .and_then(|s| in_window(s, window))
                .is_none()
            {
                quote = None;
            }
        }
        rows.push(HistoryRow {
            seq,
            created_at,
            sender_role: row.get(0)?,
            sender_name: row.get(1)?,
            content: row.get(2)?,
            quote,
            attachments: parse_json_or_default(&row.get::<_, String>(4)?),
        });
    }
    Ok(rows)
}

#[cfg(test)]
mod tests {
    use super::*;

    const CHAT: &str = "conv-web-default";
    const AT: &str = "2025-01-01T00:00:00.1Z";
    const END: &str = "2025-01-01T00:00:00.100000002Z";

    fn insert(db: &Db, seq: i64, chat: &str, time: &str, name: &str, text: &str) {
        db.with_conn(|conn| {
            conn.execute(
                "INSERT INTO messages (id, seq, conversation_id, created_at, sender_role, sender_name, content)
                 VALUES ('m' || ?1, ?1, ?2, ?3, 'user', ?4, ?5)",
                params![seq, chat, time, name, text],
            )?;
            Ok(())
        }).unwrap();
    }

    fn page(db: &Db, after: Option<i64>, limit: usize) -> AppResult<HistoryPage> {
        db.history_page(
            CHAT,
            AT.parse().unwrap(),
            END.parse().unwrap(),
            None,
            None,
            after,
            limit,
        )
    }

    #[test]
    fn pages_by_exact_instant_then_seq_across_offsets_and_fraction_widths() {
        let db = Db::open_in_memory().unwrap();
        for (seq, time) in [
            (1, "2025-01-01T00:00:00.100000001Z"),
            (2, "2024-12-31T19:00:00.100-05:00"),
            (3, "2025-01-01T08:00:00.100000+08:00"),
            (4, AT),
            (5, "2025-01-01T00:00:00.099999999Z"),
            (6, END),
        ] {
            insert(&db, seq, CHAT, time, "甲", "消息");
        }
        let first = page(&db, None, 2).unwrap();
        let last = page(&db, first.next, 2).unwrap();
        assert_eq!((first.total, first.next), (4, Some(3)));
        assert_eq!((last.total, last.next), (4, None));
        let seqs: Vec<_> = first.rows.iter().chain(&last.rows).map(|r| r.seq).collect();
        assert_eq!(seqs, [2, 3, 4, 1]);
        assert_eq!(
            first.rows[0].created_at,
            AT.parse::<DateTime<Utc>>().unwrap()
        );
        for seq in [5, 6, 999] {
            assert!(matches!(
                page(&db, Some(seq), 2),
                Err(AppError::BadRequest(_))
            ));
        }
    }

    #[test]
    fn literal_search_and_cursor_use_the_same_scope() {
        let db = Db::open_in_memory().unwrap();
        let other = db.create_web_conversation(None).unwrap();
        insert(&db, 1, CHAT, AT, "甲", "前%_后");
        insert(&db, 2, CHAT, AT, "甲", "前后");
        insert(&db, 3, CHAT, AT, "甲乙", "%_");
        insert(&db, 4, &other.id, AT, "甲", "%_");
        insert(&db, 5, CHAT, AT, "甲", "%_");
        insert(&db, 6, CHAT, AT, "甲", "%_");
        db.with_conn(|conn| {
            conn.execute_batch(
                "UPDATE messages SET delivery_status = 'failed' WHERE seq = 5;
                                UPDATE messages SET delivery_status = 'pending' WHERE seq = 6;",
            )?;
            Ok(())
        })
        .unwrap();
        let search = |after| {
            db.history_page(
                CHAT,
                AT.parse().unwrap(),
                END.parse().unwrap(),
                Some("%_"),
                Some("甲"),
                after,
                1,
            )
        };
        let first = search(None).unwrap();
        assert_eq!((first.total, first.next), (2, Some(1)));
        let last = search(first.next).unwrap();
        assert_eq!((last.total, last.rows[0].seq, last.next), (2, 6, None));
        for seq in 2..=5 {
            assert!(matches!(search(Some(seq)), Err(AppError::BadRequest(_))));
        }
    }

    #[test]
    fn quotes_require_a_visible_source_but_not_on_the_same_page() {
        let db = Db::open_in_memory().unwrap();
        let other = db.create_web_conversation(None).unwrap();
        insert(&db, 1, CHAT, AT, "甲", "原文");
        insert(&db, 2, CHAT, END, "甲", "窗口外");
        insert(&db, 3, &other.id, AT, "甲", "其他会话");
        insert(&db, 4, CHAT, AT, "甲", "发送失败");
        insert(&db, 5, CHAT, AT, "乙", "回复");
        for source in [1, 2, 3, 4, 999] {
            let quote = MessageQuoteDto {
                message_id: format!("m{source}"),
                sender_name: "甲".into(),
                snippet: "原文".into(),
            };
            db.with_conn(|conn| {
                conn.execute(
                    "UPDATE messages SET delivery_status = 'failed' WHERE seq = 4",
                    [],
                )?;
                conn.execute(
                    "UPDATE messages SET reply_to_json = ?1, attachments_json = ?2 WHERE seq = 5",
                    params![
                        serde_json::to_string(&quote)?,
                        r#"[{"url":"/a","mimeType":"image/png","filename":"a.png","sizeBytes":10}]"#
                    ],
                )?;
                Ok(())
            })
            .unwrap();
            let result = page(&db, Some(1), 1).unwrap();
            assert_eq!(result.rows[0].quote, (source == 1).then_some(quote));
            assert_eq!(result.rows[0].attachments[0].filename, "a.png");
        }
    }

    #[test]
    fn byte_limit_is_cumulative_and_only_counts_the_requested_page() {
        let db = Db::open_in_memory().unwrap();
        for seq in 1..=2 {
            insert(&db, seq, CHAT, AT, "甲", "");
        }
        db.with_conn(|conn| {
            conn.execute("UPDATE messages SET content = printf('%8388609s', '')", [])?;
            Ok(())
        })
        .unwrap();
        assert_eq!(page(&db, None, 1).unwrap().total, 2);
        assert!(
            matches!(page(&db, None, 20_000), Err(AppError::BadRequest(s)) if s.contains("缩小"))
        );
    }
}
