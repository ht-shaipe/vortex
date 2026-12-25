-- ============================================================
-- 021 · 按天用量汇总表
-- 热力图、趋势图等统计改为读取本表，不再依赖 usage_history 明细。
-- 清理请求日志（usage_history）不会影响统计；本表按
-- (date, provider, model, connection_id) 唯一，写入请求时增量 upsert。
-- 日期取本地时区 YYYY-MM-DD，与前端 ymd() 本地日期口径一致。
-- ============================================================

CREATE TABLE IF NOT EXISTS usage_daily (
    date TEXT NOT NULL,
    provider TEXT NOT NULL DEFAULT '',
    model TEXT NOT NULL DEFAULT '',
    connection_id TEXT NOT NULL DEFAULT '',
    requests INTEGER NOT NULL DEFAULT 0,
    errors INTEGER NOT NULL DEFAULT 0,
    estimated_count INTEGER NOT NULL DEFAULT 0,
    tokens_input INTEGER NOT NULL DEFAULT 0,
    tokens_output INTEGER NOT NULL DEFAULT 0,
    tokens_cache_read INTEGER NOT NULL DEFAULT 0,
    tokens_cache_creation INTEGER NOT NULL DEFAULT 0,
    tokens_reasoning INTEGER NOT NULL DEFAULT 0,
    saved_tokens INTEGER NOT NULL DEFAULT 0,
    cost REAL NOT NULL DEFAULT 0.0,
    latency_sum_ms INTEGER NOT NULL DEFAULT 0,
    latency_count INTEGER NOT NULL DEFAULT 0,
    PRIMARY KEY (date, provider, model, connection_id)
);

CREATE INDEX IF NOT EXISTS idx_usage_daily_date ON usage_daily (date DESC);

-- 一次性从存量 usage_history 回填按天汇总（老用户升级后历史统计不丢）
INSERT OR IGNORE INTO usage_daily (
    date, provider, model, connection_id,
    requests, errors, estimated_count,
    tokens_input, tokens_output, tokens_cache_read, tokens_cache_creation,
    tokens_reasoning, saved_tokens, cost,
    latency_sum_ms, latency_count
)
SELECT
    DATE(timestamp, 'localtime'),
    COALESCE(provider, ''),
    COALESCE(model, ''),
    COALESCE(connection_id, ''),
    COUNT(*),
    SUM(CASE WHEN success = 0 THEN 1 ELSE 0 END),
    SUM(CASE WHEN usage_estimated = 1 THEN 1 ELSE 0 END),
    COALESCE(SUM(tokens_input), 0),
    COALESCE(SUM(tokens_output), 0),
    COALESCE(SUM(tokens_cache_read), 0),
    COALESCE(SUM(tokens_cache_creation), 0),
    COALESCE(SUM(tokens_reasoning), 0),
    COALESCE(SUM(saved_tokens), 0),
    COALESCE(SUM(cost), 0.0),
    COALESCE(SUM(latency_ms), 0),
    COUNT(latency_ms)
FROM usage_history
WHERE DATE(timestamp, 'localtime') IS NOT NULL
GROUP BY
    DATE(timestamp, 'localtime'),
    COALESCE(provider, ''),
    COALESCE(model, ''),
    COALESCE(connection_id, '');
