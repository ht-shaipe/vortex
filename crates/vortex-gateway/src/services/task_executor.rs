//! hub 下发任务的本地执行器。
//!
//! [`push_service`](super::push_service) 收到 `TaskAssign` 后按 `task_type`
//! 分发到这里执行；本模块负责把任务 payload 翻译成网关本地操作：
//!
//! - **配置下发（task_type=2）**：payload 为 JSON 对象，支持两个配置段
//!   （均可选，至少一段），全部 DB 写入在**同一 SQLite 事务**内完成，
//!   任一段失败整体自动回滚（原子生效），事务提交后再同步内存限流器：
//!   - `settings`：对象，浅合并进 `key_value("settings","general")`
//!     （与管理端 `POST /api/settings` 同一语义，缺失键不覆盖）；
//!   - `rateLimits`：数组，逐条 upsert 限流上限（同 `POST /api/rate-limits`），
//!     提交后同步 `RateLimiter::set_cap` 内存镜像。
//!
//!   引擎每请求实时读库，事务提交即对后续请求生效。
//! - **运维指令（task_type=3）**：payload 为 JSON 对象 `{"command": "..."}`
//!   或裸指令名字符串，支持：
//!   - `reload`：从 DB 重载全部限流上限到内存限流器（热同步内存镜像）；
//!   - `clear-cache`：清空易失性内存路由状态（限流用量窗口、粘性会话、
//!     终端粘性绑定、模型占用记录），不动任何持久化数据；
//!   - `status`：返回网关运行快照（版本/端口/推送连接态/限流条数）。
//! - **升级（1）/检查更新（4）/未指定（0）**：网关无升级与更新检查能力，
//!   由 `push_service` 直接上报失败，不进入本执行器。
//!
//! 执行方法为**同步阻塞**签名（内部直接做 SQLite I/O），调用方
//! （`push_service`）负责用 `tokio::task::spawn_blocking` 移出异步运行时。

use serde_json::{json, Value};

use vortex_store::db;

use crate::AppState;

/// 任务执行器：把 hub 下发的任务映射为网关本地操作。
///
/// 抽成 trait 便于 `push_service` 单测注入假执行器；生产路径使用
/// [`GatewayTaskExecutor`]。
pub trait TaskExecutor: Send + Sync + 'static {
    /// 执行任务，成功返回结果描述（落 `cor_task.result`），失败返回错误信息。
    ///
    /// 同步阻塞签名（含 SQLite I/O）：调用方必须放在 `spawn_blocking`
    /// 线程池执行，勿在异步运行时线程直接调用。
    fn execute(&self, task_type: i32, payload: &str) -> Result<String, String>;
}

/// 网关任务执行器：只捕获执行所需的最小状态（便于单测脱离完整 AppState 构造）。
pub struct GatewayTaskExecutor {
    /// SQLite 连接池（读 settings / rate_limits）。
    db_pool: db::core::DbPool,
    /// 内存限流器（set_cap 内存镜像同步 / reset_usage 清用量窗口）。
    rate_limiter: vortex_router::routing::rate_limiter::RateLimiter,
    /// 粘性会话管理器（clear-cache 清空）。
    sticky_session: vortex_router::proxy::sticky_session::StickySessionManager,
    /// 终端粘性模型追踪器（clear-cache 清空）。
    agent_sticky: vortex_router::routing::agent_sticky::AgentStickyTracker,
    /// 模型占用追踪器（clear-cache 清空）。
    occupancy: vortex_router::routing::occupancy::OccupancyTracker,
    /// hub 推送连接状态（status 指令快照用）。
    push_connected: super::push_service::PushConnected,
    /// 代理端口（status 指令快照用）。
    proxy_port: u16,
}

impl GatewayTaskExecutor {
    /// 从应用全局状态捕获执行所需的最小状态集。
    pub fn from_state(state: &AppState) -> Self {
        Self {
            db_pool: state.db_pool.clone(),
            rate_limiter: state.rate_limiter.clone(),
            sticky_session: state.sticky_session.clone(),
            agent_sticky: state.agent_sticky.clone(),
            occupancy: state.occupancy.clone(),
            push_connected: state.push_connected.clone(),
            proxy_port: state.proxy_port,
        }
    }

    /// 配置下发：settings 浅合并 + rateLimits upsert，同一事务原子生效。
    fn execute_config(&self, payload: &str) -> Result<String, String> {
        let root: Value = serde_json::from_str(payload)
            .map_err(|e| format!("CONFIG payload 不是合法 JSON: {e}"))?;
        let obj = root
            .as_object()
            .ok_or_else(|| "CONFIG payload 需为 JSON 对象".to_string())?;
        let settings = obj.get("settings").filter(|v| v.is_object());
        let rate_limits = obj.get("rateLimits").filter(|v| v.is_array());
        if settings.is_none() && rate_limits.is_none() {
            return Err("CONFIG payload 需包含 settings 或 rateLimits 配置段".to_string());
        }

        // rateLimits 数组项预先反序列化校验（非法项在开事务前就失败）
        let mut caps: Vec<db::rate_limits::UpsertRateLimitCap> = Vec::new();
        if let Some(items) = rate_limits.and_then(|v| v.as_array()) {
            for (idx, item) in items.iter().enumerate() {
                let cap: db::rate_limits::UpsertRateLimitCap = serde_json::from_value(item.clone())
                    .map_err(|e| format!("rateLimits[{idx}] 字段不合法: {e}"))?;
                if cap.provider.trim().is_empty() || cap.model.trim().is_empty() {
                    return Err(format!("rateLimits[{idx}] 缺少 provider/model"));
                }
                caps.push(cap);
            }
        }

        // 同一事务：任一步失败整体回滚（原子生效、可回滚）
        let settings_count = settings.and_then(|v| v.as_object()).map(|m| m.len()).unwrap_or(0);
        let mut conn = db::core::get_conn(&self.db_pool).map_err(|e| e.to_string())?;
        let tx = conn
            .transaction()
            .map_err(|e| format!("开启事务失败: {e}"))?;
        if let Some(updates) = settings {
            db::settings::update_settings(&tx, &json!({ "general": updates }))
                .map_err(|e| format!("settings 段应用失败: {e}"))?;
        }
        for cap in &caps {
            db::rate_limits::upsert_cap(&tx, cap)
                .map_err(|e| format!("rateLimits 段应用失败（{}:{}）: {e}", cap.provider, cap.model))?;
        }
        tx.commit().map_err(|e| format!("事务提交失败: {e}"))?;

        // 事务提交后再同步内存限流器镜像（读回已提交的规范值，内存操作不会失败）
        let mut sections: Vec<String> = Vec::new();
        if settings_count > 0 {
            sections.push(format!("settings {settings_count} 项"));
        }
        if !caps.is_empty() {
            let synced = self.sync_caps_from_db()?;
            sections.push(format!(
                "rateLimits {} 条（内存镜像已同步 {} 条）",
                caps.len(),
                synced
            ));
        }
        Ok(if sections.is_empty() {
            "配置已应用（无变更段）".to_string()
        } else {
            format!("配置已应用：{}", sections.join("，"))
        })
    }

    /// 把 DB 中的限流上限全量对账进内存限流器，返回生效（活跃）条数。
    ///
    /// - 活跃上限：按 DB 值设置内存镜像；
    /// - 非活跃上限：以全空上限覆盖，解除此前内存中残留的旧限额
    ///   （`set_cap` 无法删除条目，空上限等效于不限流）。
    ///
    /// 注意：DB 中已删除的上限无法经此路径解除（内存条目残留），
    /// 需重启进程清空（与管理端 `DELETE /api/rate-limits` 同一局限）。
    fn sync_caps_from_db(&self) -> Result<usize, String> {
        let conn = db::core::get_conn(&self.db_pool).map_err(|e| e.to_string())?;
        let caps = db::rate_limits::list_caps(&conn).map_err(|e| e.to_string())?;
        let mut active = 0usize;
        for cap in &caps {
            if cap.is_active {
                self.rate_limiter.set_cap(
                    &cap.provider,
                    &cap.model,
                    cap.connection_id.as_deref(),
                    cap.rpm,
                    cap.rpd,
                    cap.tpm,
                    cap.tpd,
                );
                active += 1;
            } else {
                self.rate_limiter.set_cap(
                    &cap.provider,
                    &cap.model,
                    cap.connection_id.as_deref(),
                    None,
                    None,
                    None,
                    None,
                );
            }
        }
        Ok(active)
    }

    /// 运维指令：reload / clear-cache / status。
    fn execute_command(&self, payload: &str) -> Result<String, String> {
        let command = parse_command(payload)?;
        match command.as_str() {
            "reload" => {
                let count = self.sync_caps_from_db()?;
                Ok(format!("已从 DB 重载限流上限：生效 {count} 条（停用上限已解除内存残留）"))
            }
            "clear-cache" => {
                self.rate_limiter.reset_usage();
                self.sticky_session.reset();
                self.agent_sticky.reset();
                self.occupancy.reset();
                Ok("已清空内存路由状态：限流用量窗口、粘性会话、终端粘性绑定、模型占用".to_string())
            }
            "status" => {
                let conn = db::core::get_conn(&self.db_pool).map_err(|e| e.to_string())?;
                let caps = db::rate_limits::list_caps(&conn).map_err(|e| e.to_string())?;
                Ok(json!({
                    "version": env!("CARGO_PKG_VERSION"),
                    "proxyPort": self.proxy_port,
                    "pushConnected": self.push_connected.load(std::sync::atomic::Ordering::Relaxed),
                    "rateLimitCaps": caps.len(),
                })
                .to_string())
            }
            other => Err(format!("未知指令: {other}（支持 reload / clear-cache / status）")),
        }
    }
}

impl TaskExecutor for GatewayTaskExecutor {
    fn execute(&self, task_type: i32, payload: &str) -> Result<String, String> {
        match task_type {
            // 协议契约：2 配置下发 / 3 指令（其余类型由 push_service 提前拦截）
            2 => self.execute_config(payload),
            3 => self.execute_command(payload),
            other => Err(format!("执行器不支持任务类型 {other}")),
        }
    }
}

/// 解析指令名：payload 支持 `{"command": "reload"}` 对象、裸 `"reload"`
/// JSON 字符串或裸 `reload` 文本，统一小写返回。
fn parse_command(payload: &str) -> Result<String, String> {
    let raw = payload.trim();
    if raw.is_empty() {
        return Err("COMMAND payload 为空（支持 reload / clear-cache / status）".to_string());
    }
    if let Ok(v) = serde_json::from_str::<Value>(raw) {
        if let Some(obj) = v.as_object() {
            let cmd = obj
                .get("command")
                .or_else(|| obj.get("cmd"))
                .and_then(|c| c.as_str())
                .ok_or_else(|| "COMMAND payload 缺少 command 字段".to_string())?;
            return Ok(cmd.trim().to_lowercase());
        }
        if let Some(s) = v.as_str() {
            return Ok(s.trim().to_lowercase());
        }
    }
    // 非 JSON 文本（或带引号包裹失败的形式）整体作为指令名
    let unquoted = raw
        .strip_prefix('"')
        .and_then(|s| s.strip_suffix('"'))
        .unwrap_or(raw);
    Ok(unquoted.trim().to_lowercase())
}

#[cfg(test)]
mod tests {
    use super::*;

    struct TestContext {
        executor: GatewayTaskExecutor,
        _dir: tempfile::TempDir,
    }

    fn executor() -> TestContext {
        let dir = tempfile::tempdir().unwrap();
        let dir_path = dir.path().to_path_buf();
        let pool = db::core::init_pool(&dir_path, "test-key".to_string()).unwrap();
        db::core::run_migrations(&pool).unwrap();
        let executor = GatewayTaskExecutor {
            db_pool: pool,
            rate_limiter: vortex_router::routing::rate_limiter::RateLimiter::new(),
            sticky_session: vortex_router::proxy::sticky_session::StickySessionManager::new(),
            agent_sticky: vortex_router::routing::agent_sticky::AgentStickyTracker::new(),
            occupancy: vortex_router::routing::occupancy::OccupancyTracker::new(),
            push_connected: super::super::push_service::push_connected(),
            proxy_port: 10168,
        };
        TestContext { executor, _dir: dir }
    }

    /// 取测试连接做断言（返回类型经推断获得，无需显式命名 r2d2 类型）。
    fn conn(ctx: &TestContext) -> db::core::DbPool {
        ctx.executor.db_pool.clone()
    }

    #[test]
    fn config_requires_known_section() {
        let ctx = executor();
        let err = ctx.executor.execute(2, "{}").unwrap_err();
        assert!(err.contains("settings 或 rateLimits"), "{err}");
        let err = ctx.executor.execute(2, "not-json").unwrap_err();
        assert!(err.contains("JSON"), "{err}");
        let err = ctx.executor.execute(2, r#"["rateLimits"]"#).unwrap_err();
        assert!(err.contains("JSON 对象"), "{err}");
    }

    #[test]
    fn config_applies_settings_and_rate_limits() {
        let ctx = executor();
        let result = ctx
            .executor
            .execute(
                2,
                r#"{"settings":{"compressionLevel":"none"},"rateLimits":[{"provider":"openai","model":"gpt-4o","rpm":60,"tpd":1000000}]}"#,
            )
            .unwrap();
        assert!(result.contains("settings 1 项"), "{result}");
        assert!(result.contains("rateLimits 1 条"), "{result}");

        let conn = db::core::get_conn(&conn(&ctx)).unwrap();
        let general = db::settings::get(&conn, "settings", "general")
            .unwrap()
            .expect("general 应存在");
        assert_eq!(general["compressionLevel"], "none");
        let cap = db::rate_limits::get_cap(&conn, "openai", "gpt-4o", None)
            .unwrap()
            .expect("上限应存在");
        assert_eq!(cap.rpm, Some(60));
        assert_eq!(cap.tpd, Some(1_000_000));

        // 内存限流器镜像已同步：60 RPM 上限放行 60 次，第 61 次被拒
        let limiter = &ctx.executor.rate_limiter;
        let mut passed = 0;
        for _ in 0..61 {
            if limiter.check("openai", "gpt-4o", None, 0) {
                limiter.record("openai", "gpt-4o", None, 0);
                passed += 1;
            }
        }
        assert_eq!(passed, 60, "60 RPM 上限应放行 60 次");
        assert!(!limiter.check("openai", "gpt-4o", None, 0));
    }

    #[test]
    fn config_settings_merge_keeps_existing_keys() {
        let ctx = executor();
        // 先写入两个键
        ctx.executor
            .execute(2, r#"{"settings":{"compressionLevel":"minimal","pushEnabled":true}}"#)
            .unwrap();
        // 再只下发其中一个键：浅合并不清空其它键
        ctx.executor
            .execute(2, r#"{"settings":{"compressionLevel":"aggressive"}}"#)
            .unwrap();
        let conn = db::core::get_conn(&conn(&ctx)).unwrap();
        let general = db::settings::get(&conn, "settings", "general").unwrap().unwrap();
        assert_eq!(general["compressionLevel"], "aggressive");
        assert_eq!(general["pushEnabled"], true);
    }

    #[test]
    fn config_invalid_rate_limit_item_fails_whole_transaction() {
        let ctx = executor();
        // settings 段合法 + rateLimits 段缺 provider：整个事务回滚，settings 也不生效
        let err = ctx
            .executor
            .execute(
                2,
                r#"{"settings":{"compressionLevel":"none"},"rateLimits":[{"provider":"","model":"gpt-4o"}]}"#,
            )
            .unwrap_err();
        assert!(err.contains("provider"), "{err}");
        let conn = db::core::get_conn(&conn(&ctx)).unwrap();
        let general = db::settings::get(&conn, "settings", "general")
            .unwrap()
            .unwrap_or_default();
        assert!(
            general.get("compressionLevel").is_none(),
            "事务回滚后 settings 不应生效"
        );
    }

    #[test]
    fn command_reload_syncs_caps_from_db() {
        let ctx = executor();
        {
            let conn = db::core::get_conn(&conn(&ctx)).unwrap();
            db::rate_limits::upsert_cap(
                &conn,
                &db::rate_limits::UpsertRateLimitCap {
                    provider: "deepseek".into(),
                    model: "deepseek-chat".into(),
                    connection_id: None,
                    rpm: Some(5),
                    rpd: None,
                    tpm: None,
                    tpd: None,
                    is_active: None,
                },
            )
            .unwrap();
        }
        let result = ctx.executor.execute(3, r#"{"command":"reload"}"#).unwrap();
        assert!(result.contains("1 条"), "{result}");
        // 5 RPM 上限经 reload 生效：第 6 次请求被拒
        let limiter = &ctx.executor.rate_limiter;
        for _ in 0..5 {
            assert!(limiter.check("deepseek", "deepseek-chat", None, 0));
            limiter.record("deepseek", "deepseek-chat", None, 0);
        }
        assert!(!limiter.check("deepseek", "deepseek-chat", None, 0));
    }

    #[test]
    fn command_reload_neutralizes_inactive_caps() {
        let ctx = executor();
        let limiter = &ctx.executor.rate_limiter;
        // 模拟历史上活跃的 1 RPM 上限：内存已生效（第 2 次请求被拒）
        limiter.set_cap("openai", "gpt-4o", None, Some(1), None, None, None);
        assert!(limiter.check("openai", "gpt-4o", None, 0));
        limiter.record("openai", "gpt-4o", None, 0);
        assert!(!limiter.check("openai", "gpt-4o", None, 0));
        // DB 同键上限标记停用后 reload：内存残留限额应被解除
        {
            let conn = db::core::get_conn(&conn(&ctx)).unwrap();
            db::rate_limits::upsert_cap(
                &conn,
                &db::rate_limits::UpsertRateLimitCap {
                    provider: "openai".into(),
                    model: "gpt-4o".into(),
                    connection_id: None,
                    rpm: Some(1),
                    rpd: None,
                    tpm: None,
                    tpd: None,
                    is_active: Some(false),
                },
            )
            .unwrap();
        }
        let result = ctx.executor.execute(3, "reload").unwrap();
        assert!(result.contains("生效 0 条"), "{result}");
        // 停用上限不再限制：连续 3 次请求全部放行
        for _ in 0..3 {
            assert!(limiter.check("openai", "gpt-4o", None, 0), "停用上限不应再限流");
            limiter.record("openai", "gpt-4o", None, 0);
        }
    }

    #[test]
    fn command_clear_cache_resets_usage_windows() {
        let ctx = executor();
        let limiter = &ctx.executor.rate_limiter;
        limiter.set_cap("openai", "gpt-4o", None, Some(1), None, None, None);
        assert!(limiter.check("openai", "gpt-4o", None, 0));
        limiter.record("openai", "gpt-4o", None, 0);
        assert!(!limiter.check("openai", "gpt-4o", None, 0));

        ctx.executor.execute(3, "clear-cache").unwrap();
        // 用量窗口清空但限额保留：放行 1 次后再次被拒
        assert!(limiter.check("openai", "gpt-4o", None, 0));
        limiter.record("openai", "gpt-4o", None, 0);
        assert!(!limiter.check("openai", "gpt-4o", None, 0));
    }

    #[test]
    fn command_status_reload_and_unknown() {
        let ctx = executor();
        let r1 = ctx.executor.execute(3, "status").unwrap();
        assert!(r1.contains("10168"), "{r1}");
        assert!(r1.contains("pushConnected"), "{r1}");
        let r2 = ctx.executor.execute(3, r#""reload""#).unwrap();
        assert!(r2.contains("0 条"), "{r2}");
        let err = ctx.executor.execute(3, r#"{"command":"reboot"}"#).unwrap_err();
        assert!(err.contains("未知指令"), "{err}");
        let err = ctx.executor.execute(3, "").unwrap_err();
        assert!(err.contains("为空"), "{err}");
        let err = ctx.executor.execute(3, r#"{"nope":1}"#).unwrap_err();
        assert!(err.contains("command 字段"), "{err}");
    }

    #[test]
    fn executor_rejects_unsupported_task_types() {
        let ctx = executor();
        assert!(ctx.executor.execute(1, "{}").is_err());
        assert!(ctx.executor.execute(4, "{}").is_err());
    }
}
