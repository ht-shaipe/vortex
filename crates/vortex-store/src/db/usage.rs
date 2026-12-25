//! 用量记录与统计查询模块。
//!
//! 负责向 `usage_history` 表写入单条用量记录，并同步累加 `usage_daily`
//! 按天汇总表；统计查询优先读取 `usage_daily`，因此清理请求日志
//! （`usage_history`）不会影响热力图、趋势等历史统计。

use rusqlite::params;
use crate::db::models::{UsageDailyRow, UsageEntry, UsageStats};
use crate::error::Result;

/// 记录单条用量到 `usage_history` 表，并在同一事务内累加到 `usage_daily`。
///
/// `usage_daily` 按本地日期 + provider + model + connection_id 聚合，
/// 热力图/趋势等统计从该表读取，不受请求日志清理影响。
///
/// # 参数
/// - `conn`：数据库连接
/// - `entry`：用量记录实体
///
/// # 返回
/// 成功返回 `Ok(())`
pub fn record(conn: &rusqlite::Connection, entry: &UsageEntry) -> Result<()> {
    let provider = entry.provider.as_deref().unwrap_or("");
    let model = entry.model.as_deref().unwrap_or("");
    let connection_id = entry.connection_id.as_deref().unwrap_or("");
    let errors: i32 = if entry.success { 0 } else { 1 };
    let estimated: i32 = if entry.usage_estimated { 1 } else { 0 };
    let latency_sum = entry.latency_ms.unwrap_or(0);
    let latency_count: i32 = if entry.latency_ms.is_some() { 1 } else { 0 };

    let tx = conn.unchecked_transaction()?;
    tx.execute(
        "INSERT INTO usage_history \
         (provider, model, connection_id, api_key_id, api_key_name, \
         tokens_input, tokens_output, tokens_cache_read, tokens_cache_creation, \
         tokens_reasoning, service_tier, status, success, error_code, \
         latency_ms, ttft_ms, cost, usage_estimated, saved_tokens, agent, timestamp) \
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14, ?15, ?16, ?17, ?18, ?19, ?20, ?21)",
        params![
            entry.provider, entry.model, entry.connection_id,
            entry.api_key_id, entry.api_key_name,
            entry.tokens_input, entry.tokens_output, entry.tokens_cache_read,
            entry.tokens_cache_creation, entry.tokens_reasoning,
            entry.service_tier, entry.status, entry.success as i32,
            entry.error_code, entry.latency_ms, entry.ttft_ms,
            entry.cost, entry.usage_estimated as i32, entry.saved_tokens, entry.agent, entry.timestamp
        ],
    )?;
    tx.execute(
        "INSERT INTO usage_daily ( \
         date, provider, model, connection_id, \
         requests, errors, estimated_count, \
         tokens_input, tokens_output, tokens_cache_read, tokens_cache_creation, \
         tokens_reasoning, saved_tokens, cost, latency_sum_ms, latency_count) \
         VALUES (DATE(?1, 'localtime'), ?2, ?3, ?4, 1, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14, ?15) \
         ON CONFLICT(date, provider, model, connection_id) DO UPDATE SET \
         requests = usage_daily.requests + 1, \
         errors = usage_daily.errors + excluded.errors, \
         estimated_count = usage_daily.estimated_count + excluded.estimated_count, \
         tokens_input = usage_daily.tokens_input + excluded.tokens_input, \
         tokens_output = usage_daily.tokens_output + excluded.tokens_output, \
         tokens_cache_read = usage_daily.tokens_cache_read + excluded.tokens_cache_read, \
         tokens_cache_creation = usage_daily.tokens_cache_creation + excluded.tokens_cache_creation, \
         tokens_reasoning = usage_daily.tokens_reasoning + excluded.tokens_reasoning, \
         saved_tokens = usage_daily.saved_tokens + excluded.saved_tokens, \
         cost = usage_daily.cost + excluded.cost, \
         latency_sum_ms = usage_daily.latency_sum_ms + excluded.latency_sum_ms, \
         latency_count = usage_daily.latency_count + excluded.latency_count",
        params![
            entry.timestamp, provider, model, connection_id,
            errors, estimated,
            entry.tokens_input, entry.tokens_output, entry.tokens_cache_read,
            entry.tokens_cache_creation, entry.tokens_reasoning,
            entry.saved_tokens, entry.cost, latency_sum, latency_count
        ],
    )?;
    tx.commit()?;
    Ok(())
}

/// 聚合查询用量统计。
///
/// 可选指定起始时间过滤。返回总量指标（请求数、Token 数、费用、平均延迟、成功率）
/// 以及按提供方、模型、日期（最近 30 天）分维度的统计。
///
/// # 参数
/// - `conn`：数据库连接
/// - `since`：起始时间过滤（可选，RFC3339 格式）
///
/// # 返回
/// 聚合后的 `UsageStats` 统计结果
pub fn get_stats(conn: &rusqlite::Connection, since: Option<&str>) -> Result<UsageStats> {
    // 构建日期过滤 WHERE 子句（对单引号做转义防注入）；`since` 可为本地日期
    // YYYY-MM-DD（直接比较，避免时区偏移）或 RFC3339（转换到本地日期）
    let since_date = |s: &str| {
        let e = s.replace('\'', "''");
        format!("CASE WHEN LENGTH('{e}') = 10 THEN '{e}' ELSE DATE('{e}', 'localtime') END")
    };
    let where_clause = since
        .map(|s| format!("WHERE date >= {}", since_date(s)))
        .unwrap_or_default();

    // 总请求数
    let total_requests: i64 = conn.query_row(
        &format!("SELECT COALESCE(SUM(requests), 0) FROM usage_daily {}", where_clause), [], |row| row.get(0)
    ).unwrap_or(0);

    // 总输入 Token 数
    let total_tokens_input: i64 = conn.query_row(
        &format!("SELECT COALESCE(SUM(tokens_input), 0) FROM usage_daily {}", where_clause), [], |row| row.get(0)
    ).unwrap_or(0);

    // 总输出 Token 数
    let total_tokens_output: i64 = conn.query_row(
        &format!("SELECT COALESCE(SUM(tokens_output), 0) FROM usage_daily {}", where_clause), [], |row| row.get(0)
    ).unwrap_or(0);

    // 总费用
    let total_cost: f64 = conn.query_row(
        &format!("SELECT COALESCE(SUM(cost), 0.0) FROM usage_daily {}", where_clause), [], |row| row.get(0)
    ).unwrap_or(0.0);

    // 错误请求数（用于计算成功率）
    let error_count: i64 = conn.query_row(
        &format!("SELECT COALESCE(SUM(errors), 0) FROM usage_daily {}", where_clause), [], |row| row.get(0)
    ).unwrap_or(0);

    // 延迟总和与样本数（仅统计有 latency_ms 的请求）
    let (latency_sum, latency_count): (f64, i64) = conn.query_row(
        &format!("SELECT COALESCE(SUM(latency_sum_ms), 0.0), COALESCE(SUM(latency_count), 0) FROM usage_daily {}", where_clause),
        [],
        |row| Ok((row.get(0)?, row.get(1)?)),
    ).unwrap_or((0.0, 0));

    // 平均延迟（无样本时为 0）
    let avg_latency = if latency_count > 0 {
        latency_sum / latency_count as f64
    } else {
        0.0
    };

    // 成功率（无请求时默认 1.0）
    let success_count = total_requests - error_count;
    let success_rate = if total_requests > 0 {
        success_count as f64 / total_requests as f64
    } else {
        1.0
    };

    // 估算请求数（上游未返回用量，按内容估算）
    let estimated_count: i64 = conn.query_row(
        &format!("SELECT COALESCE(SUM(estimated_count), 0) FROM usage_daily {}", where_clause), [], |row| row.get(0)
    ).unwrap_or(0);

    // Prompt 压缩节省的总 Token 数
    let total_saved_tokens: i64 = conn.query_row(
        &format!("SELECT COALESCE(SUM(saved_tokens), 0) FROM usage_daily {}", where_clause), [], |row| row.get(0)
    ).unwrap_or(0);

    // 按提供方分组统计请求数
    let mut by_provider = serde_json::Map::new();
    // NULLIF：汇总表把历史 NULL 归一为空串，这里仍展示为「未知」
    let sql = format!("SELECT COALESCE(NULLIF(provider, ''), '未知') as provider, SUM(requests) as cnt FROM usage_daily {} GROUP BY provider", where_clause);
    let mut stmt = conn.prepare(&sql)?;
    let rows = stmt.query_map([], |row| {
        let provider: String = row.get(0)?;
        let count: i64 = row.get(1)?;
        Ok((provider, count))
    })?;
    for row in rows {
        let (provider, count) = row?;
        by_provider.insert(provider, serde_json::Value::Number(count.into()));
    }

    // 按模型分组统计请求数
    let mut by_model = serde_json::Map::new();
    let sql2 = format!("SELECT COALESCE(NULLIF(model, ''), '未知') as model, SUM(requests) as cnt FROM usage_daily {} GROUP BY model", where_clause);
    let mut stmt2 = conn.prepare(&sql2)?;
    let rows2 = stmt2.query_map([], |row| {
        let model: String = row.get(0)?;
        let count: i64 = row.get(1)?;
        Ok((model, count))
    })?;
    for row in rows2 {
        let (model, count) = row?;
        by_model.insert(model, serde_json::Value::Number(count.into()));
    }

    // 按日期分组统计（最近 30 天）
    let mut by_day = serde_json::Map::new();
    let sql3 = format!(
        "SELECT date, SUM(requests) as cnt, COALESCE(SUM(tokens_input), 0) as tin, COALESCE(SUM(tokens_output), 0) as tout \
         FROM usage_daily {} GROUP BY date ORDER BY date DESC LIMIT 30",
        where_clause
    );
    let mut stmt3 = conn.prepare(&sql3)?;
    let rows3 = stmt3.query_map([], |row| {
        let day: String = row.get(0)?;
        let count: i64 = row.get(1)?;
        let tin: i64 = row.get(2)?;
        let tout: i64 = row.get(3)?;
        Ok((day, count, tin, tout))
    })?;
    for row in rows3 {
        let (day, count, tin, tout) = row?;
        by_day.insert(day, serde_json::json!({
            "requests": count,
            "tokens_input": tin,
            "tokens_output": tout
        }));
    }

    Ok(UsageStats {
        total_requests,
        total_tokens_input,
        total_tokens_output,
        total_cost,
        avg_latency_ms: avg_latency,
        success_rate,
        estimated_count,
        total_saved_tokens,
        by_provider: serde_json::Value::Object(by_provider),
        by_model: serde_json::Value::Object(by_model),
        by_day: serde_json::Value::Object(by_day),
    })
}

/// 查询按天汇总行（供统计接口与前端使用）。
///
/// 可选按日期闭区间 `[start, end]` 与 provider 过滤；按日期升序返回。
pub fn list_daily(
    conn: &rusqlite::Connection,
    start: Option<&str>,
    end: Option<&str>,
    provider: Option<&str>,
) -> Result<Vec<UsageDailyRow>> {
    let mut stmt = conn.prepare(
        "SELECT date, provider, model, connection_id, \
         requests, errors, estimated_count, \
         tokens_input, tokens_output, tokens_cache_read, tokens_cache_creation, \
         tokens_reasoning, saved_tokens, cost, latency_sum_ms, latency_count \
         FROM usage_daily \
         WHERE (?1 IS NULL OR date >= ?1) \
           AND (?2 IS NULL OR date <= ?2) \
           AND (?3 IS NULL OR provider = ?3) \
         ORDER BY date ASC, provider ASC, model ASC, connection_id ASC"
    )?;
    let rows = stmt.query_map(params![start, end, provider], |row| {
        Ok(UsageDailyRow {
            date: row.get(0)?,
            provider: row.get(1)?,
            model: row.get(2)?,
            connection_id: row.get(3)?,
            requests: row.get(4)?,
            errors: row.get(5)?,
            estimated_count: row.get(6)?,
            tokens_input: row.get(7)?,
            tokens_output: row.get(8)?,
            tokens_cache_read: row.get(9)?,
            tokens_cache_creation: row.get(10)?,
            tokens_reasoning: row.get(11)?,
            saved_tokens: row.get(12)?,
            cost: row.get(13)?,
            latency_sum_ms: row.get(14)?,
            latency_count: row.get(15)?,
        })
    })?;
    let mut result = Vec::new();
    for row in rows {
        result.push(row?);
    }
    Ok(result)
}

/// 清空请求日志明细（`usage_history`），不动 `usage_daily` 汇总表。
///
/// 返回删除的行数。清理后热力图、趋势等统计仍完整保留。
pub fn clear_history(conn: &rusqlite::Connection) -> Result<usize> {
    Ok(conn.execute("DELETE FROM usage_history", [])?)
}

/// 清理超过保留天数的请求日志明细（`usage_history`），不动 `usage_daily`。
///
/// `keep_days` 为保留的天数（含今天）：例如 30 表示保留今天及之前 29 天。
/// 返回删除的行数。
pub fn prune_history(conn: &rusqlite::Connection, keep_days: i64) -> Result<usize> {
    if keep_days <= 0 {
        return clear_history(conn);
    }
    // 用本地「日期」做减法而不是减固定 24h：避免夏令时切换导致 cutoff 偏移，
    // 也避免超大 keep_days 在 Duration::days 处溢出 panic。
    let days_back = (keep_days - 1).min(i64::MAX) as u64;
    let today = chrono::Local::now().date_naive();
    let Some(cutoff_date) = today.checked_sub_days(chrono::Days::new(days_back)) else {
        return Ok(0); // 保留期超出可表示日期范围：视为不清理
    };
    let cutoff = cutoff_date.format("%Y-%m-%d").to_string();
    Ok(conn.execute(
        "DELETE FROM usage_history WHERE DATE(timestamp, 'localtime') < ?1",
        params![cutoff],
    )?)
}

/// 查询最近的用量记录列表。
///
/// 按时间戳降序排列，限制返回条数。
///
/// # 参数
/// - `conn`：数据库连接
/// - `limit`：最大返回条数
///
/// # 返回
/// 最近的用量记录列表
pub fn list_recent(conn: &rusqlite::Connection, limit: i64) -> Result<Vec<UsageEntry>> {
    let mut stmt = conn.prepare(
        "SELECT id, provider, model, connection_id, api_key_id, api_key_name, \
         tokens_input, tokens_output, tokens_cache_read, tokens_cache_creation, \
         tokens_reasoning, service_tier, status, success, error_code, \
         latency_ms, ttft_ms, cost, usage_estimated, saved_tokens, agent, timestamp \
         FROM usage_history ORDER BY timestamp DESC LIMIT ?1"
    )?;
    let rows = stmt.query_map(params![limit], |row| {
        Ok(UsageEntry {
            id: row.get(0)?,
            provider: row.get(1)?,
            model: row.get(2)?,
            connection_id: row.get(3)?,
            api_key_id: row.get(4)?,
            api_key_name: row.get(5)?,
            tokens_input: row.get(6)?,
            tokens_output: row.get(7)?,
            tokens_cache_read: row.get(8)?,
            tokens_cache_creation: row.get(9)?,
            tokens_reasoning: row.get(10)?,
            service_tier: row.get(11)?,
            status: row.get(12)?,
            success: row.get::<_, i32>(13)? != 0,
            error_code: row.get(14)?,
            latency_ms: row.get(15)?,
            ttft_ms: row.get(16)?,
            cost: row.get(17)?,
            usage_estimated: row.get::<_, i32>(18)? != 0,
            saved_tokens: row.get(19)?,
            agent: row.get(20)?,
            timestamp: row.get(21)?,
        })
    })?;
    let mut result = Vec::new();
    for row in rows {
        result.push(row?);
    }
    Ok(result)
}

/// 分页查询用量记录。
///
/// # 参数
/// - `conn`：数据库连接
/// - `page`：页码（从 1 开始）
/// - `page_size`：每页条数
///
/// # 返回
/// 指定页的用量记录列表
pub fn list_paginated(conn: &rusqlite::Connection, page: i64, page_size: i64) -> Result<Vec<UsageEntry>> {
    let offset = (page - 1).max(0) * page_size;
    let mut stmt = conn.prepare(
        "SELECT id, provider, model, connection_id, api_key_id, api_key_name, \
         tokens_input, tokens_output, tokens_cache_read, tokens_cache_creation, \
         tokens_reasoning, service_tier, status, success, error_code, \
         latency_ms, ttft_ms, cost, usage_estimated, saved_tokens, agent, timestamp \
         FROM usage_history ORDER BY timestamp DESC LIMIT ?1 OFFSET ?2"
    )?;
    let rows = stmt.query_map(params![page_size, offset], |row| {
        Ok(UsageEntry {
            id: row.get(0)?,
            provider: row.get(1)?,
            model: row.get(2)?,
            connection_id: row.get(3)?,
            api_key_id: row.get(4)?,
            api_key_name: row.get(5)?,
            tokens_input: row.get(6)?,
            tokens_output: row.get(7)?,
            tokens_cache_read: row.get(8)?,
            tokens_cache_creation: row.get(9)?,
            tokens_reasoning: row.get(10)?,
            service_tier: row.get(11)?,
            status: row.get(12)?,
            success: row.get::<_, i32>(13)? != 0,
            error_code: row.get(14)?,
            latency_ms: row.get(15)?,
            ttft_ms: row.get(16)?,
            cost: row.get(17)?,
            usage_estimated: row.get::<_, i32>(18)? != 0,
            saved_tokens: row.get(19)?,
            agent: row.get(20)?,
            timestamp: row.get(21)?,
        })
    })?;
    let mut result = Vec::new();
    for row in rows {
        result.push(row?);
    }
    Ok(result)
}

/// 统计用量记录总数。
pub fn count(conn: &rusqlite::Connection) -> Result<i64> {
    Ok(conn.query_row("SELECT COUNT(*) FROM usage_history", [], |row| row.get(0))?)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::db::migration::run_migrations;
    use chrono::{DateTime, Local};
    use rusqlite::Connection;

    fn setup() -> Connection {
        let conn = Connection::open_in_memory().unwrap();
        run_migrations(&conn).unwrap();
        conn
    }

    #[allow(clippy::too_many_arguments)]
    fn make_entry(
        ts: &str,
        provider: &str,
        model: &str,
        connection_id: &str,
        tokens_input: i64,
        tokens_output: i64,
        cost: f64,
        success: bool,
        latency_ms: Option<i64>,
    ) -> UsageEntry {
        UsageEntry {
            id: 0,
            provider: Some(provider.to_string()),
            model: Some(model.to_string()),
            connection_id: Some(connection_id.to_string()),
            api_key_id: None,
            api_key_name: None,
            tokens_input,
            tokens_output,
            tokens_cache_read: 0,
            tokens_cache_creation: 0,
            tokens_reasoning: 0,
            service_tier: "standard".to_string(),
            status: if success { "success".to_string() } else { "error".to_string() },
            success,
            error_code: None,
            latency_ms,
            ttft_ms: None,
            cost,
            usage_estimated: false,
            saved_tokens: 0,
            agent: None,
            timestamp: ts.to_string(),
        }
    }

    fn local_date_of(ts: &str) -> String {
        DateTime::parse_from_rfc3339(ts)
            .unwrap()
            .with_timezone(&Local)
            .format("%Y-%m-%d")
            .to_string()
    }

    /// 写入明细的同时累加 usage_daily，多次写入同一维度做增量 upsert
    #[test]
    fn record_upserts_usage_daily() {
        let conn = setup();
        let ts = "2026-01-15T12:00:00+00:00";
        let date = local_date_of(ts);

        record(&conn, &make_entry(ts, "openai", "gpt-4o", "conn-1", 10, 20, 0.1, true, Some(100))).unwrap();
        record(&conn, &make_entry(ts, "openai", "gpt-4o", "conn-1", 5, 7, 0.2, false, Some(300))).unwrap();

        let rows = list_daily(&conn, None, None, None).unwrap();
        assert_eq!(rows.len(), 1, "同一日期/提供方/模型/连接应合并为一行");
        let row = &rows[0];
        assert_eq!(row.date, date);
        assert_eq!(row.provider, "openai");
        assert_eq!(row.model, "gpt-4o");
        assert_eq!(row.connection_id, "conn-1");
        assert_eq!(row.requests, 2);
        assert_eq!(row.errors, 1);
        assert_eq!(row.tokens_input, 15);
        assert_eq!(row.tokens_output, 27);
        assert!((row.cost - 0.3).abs() < 1e-9);
        assert_eq!(row.latency_sum_ms, 400);
        assert_eq!(row.latency_count, 2);

        // 接口序列化为 camelCase，与前端 RawUsageDaily 契约一致
        let json = serde_json::to_value(row).unwrap();
        assert_eq!(json["connectionId"], "conn-1");
        assert_eq!(json["tokensInput"], 15);
        assert_eq!(json["savedTokens"], 0);

        // since 支持本地日期与 RFC3339 两种写法
        assert_eq!(get_stats(&conn, Some(&date)).unwrap().total_requests, 2);
        assert_eq!(get_stats(&conn, Some(ts)).unwrap().total_requests, 2);

        let detail: i64 = conn
            .query_row("SELECT COUNT(*) FROM usage_history", [], |r| r.get(0))
            .unwrap();
        assert_eq!(detail, 2, "usage_history 明细仍正常写入");

        // 不同模型产生独立汇总行
        record(&conn, &make_entry(ts, "openai", "gpt-4o-mini", "conn-1", 1, 2, 0.01, true, None)).unwrap();
        let rows = list_daily(&conn, None, None, None).unwrap();
        assert_eq!(rows.len(), 2);
    }

    /// 清理/裁剪请求日志后，usage_daily 与统计结果保持不变
    #[test]
    fn stats_survive_history_clear_and_prune() {
        let conn = setup();
        let old_ts = (Local::now() - chrono::Duration::days(40)).to_rfc3339();
        let recent_ts = Local::now().to_rfc3339();

        record(&conn, &make_entry(&old_ts, "anthropic", "claude", "conn-a", 100, 50, 0.5, true, Some(200))).unwrap();
        record(&conn, &make_entry(&recent_ts, "anthropic", "claude", "conn-a", 10, 5, 0.05, true, Some(100))).unwrap();

        // 裁剪：只保留最近 30 天，旧明细删除；汇总仍保留两天的数据
        let deleted = prune_history(&conn, 30).unwrap();
        assert_eq!(deleted, 1);
        let detail: i64 = conn
            .query_row("SELECT COUNT(*) FROM usage_history", [], |r| r.get(0))
            .unwrap();
        assert_eq!(detail, 1);
        let daily_rows = list_daily(&conn, None, None, None).unwrap();
        assert_eq!(daily_rows.len(), 2, "裁剪明细不得删除汇总表行");

        // 全部清空请求日志后，汇总与统计仍完整保留
        let deleted = clear_history(&conn).unwrap();
        assert_eq!(deleted, 1);
        let detail: i64 = conn
            .query_row("SELECT COUNT(*) FROM usage_history", [], |r| r.get(0))
            .unwrap();
        assert_eq!(detail, 0);

        let stats = get_stats(&conn, None).unwrap();
        assert_eq!(stats.total_requests, 2);
        assert_eq!(stats.total_tokens_input, 110);
        assert_eq!(stats.total_tokens_output, 55);
        assert!((stats.total_cost - 0.55).abs() < 1e-9);
        assert!((stats.avg_latency_ms - 150.0).abs() < 1e-9);
        assert_eq!(stats.success_rate, 1.0);
        assert_eq!(stats.by_provider["anthropic"], 2);
        assert_eq!(stats.by_day.as_object().unwrap().len(), 2);
    }

    /// 迁移 021 会从存量 usage_history 回填 usage_daily
    #[test]
    fn migration_backfills_existing_usage_history() {
        let conn = setup();
        let ts = "2026-01-20T08:00:00+00:00";
        let date = local_date_of(ts);
        record(&conn, &make_entry(ts, "deepseek", "deepseek-chat", "conn-d", 11, 22, 0.3, true, Some(150))).unwrap();
        record(&conn, &make_entry(ts, "deepseek", "deepseek-chat", "conn-d", 3, 4, 0.2, false, None)).unwrap();

        // 模拟老库：清空汇总表后重跑 021 迁移脚本回填
        conn.execute("DELETE FROM usage_daily", []).unwrap();
        conn.execute_batch(include_str!("migrations/021_usage_daily.sql")).unwrap();
        // 重复执行回填脚本应幂等：不报主键冲突、不重复累计
        conn.execute_batch(include_str!("migrations/021_usage_daily.sql")).unwrap();

        let rows = list_daily(&conn, None, None, None).unwrap();
        assert_eq!(rows.len(), 1);
        let row = &rows[0];
        assert_eq!(row.date, date);
        assert_eq!(row.requests, 2);
        assert_eq!(row.errors, 1);
        assert_eq!(row.tokens_input, 14);
        assert_eq!(row.tokens_output, 26);
        assert!((row.cost - 0.5).abs() < 1e-9);
        assert_eq!(row.latency_sum_ms, 150);
        assert_eq!(row.latency_count, 1);
    }

    /// list_daily 支持日期区间与 provider 过滤
    #[test]
    fn list_daily_filters() {
        let conn = setup();
        record(&conn, &make_entry("2026-01-10T12:00:00+00:00", "p1", "m1", "c1", 1, 1, 0.0, true, None)).unwrap();
        record(&conn, &make_entry("2026-01-15T12:00:00+00:00", "p1", "m2", "c1", 2, 2, 0.0, true, None)).unwrap();
        record(&conn, &make_entry("2026-01-20T12:00:00+00:00", "p2", "m1", "c2", 3, 3, 0.0, true, None)).unwrap();

        let dates = |rows: Vec<UsageDailyRow>| rows.into_iter().map(|r| r.date).collect::<Vec<_>>();
        let d10 = local_date_of("2026-01-10T12:00:00+00:00");
        let d20 = local_date_of("2026-01-20T12:00:00+00:00");
        assert_eq!(list_daily(&conn, Some(&d10), Some(&d10), None).unwrap().len(), 1);
        assert_eq!(list_daily(&conn, None, None, Some("p2")).unwrap().len(), 1);
        assert_eq!(list_daily(&conn, Some(&d10), Some(&d20), None).unwrap().len(), 3);
        assert_eq!(dates(list_daily(&conn, None, None, Some("p1")).unwrap()).len(), 2);
    }
}
