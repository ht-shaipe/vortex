//! 代理引擎核心
//!
//! 负责入站请求的完整处理流程：API Key 鉴权 → 路由解析 → 上游执行（含重试与熔断）
//! → 用量记录。流式响应以归一化 SSE 流返回，由入站协议层决定包装方式。

use vortex_store::db::models::{ProxyRequest, UsageEntry};
use vortex_store::db::{core as db_core, model_aliases as db_aliases, providers as db_providers, rate_limits as db_rate_limits, routing_profiles as db_routing_profiles, settings as db_settings, usage as db_usage};
use vortex_store::error::{AppError, Result};
use crate::providers::ProviderRegistry;
use crate::proxy::executor::{ExecutorFactory, ExecutorOutput};
use crate::proxy::retry::RetryPolicy;
use crate::proxy::sse::{self, SseStream, StreamUsage, UsageCallback, UsageExtract};
use crate::proxy::tool_call_rescue;
use crate::context::EngineContext;
use crate::routing::resilience::ResilienceManager;

use std::sync::Arc;
use std::time::Instant;

/// 引擎处理结果。
/// 流式响应以归一化 SSE 流返回，由入站协议层（OpenAI/Anthropic）决定如何包装。
pub enum ProxyOutput {
    /// 非流式响应（OpenAI 格式 JSON）
    Response(serde_json::Value),
    /// 流式响应（归一化为 OpenAI chunk 格式的 SSE 流）
    Stream(SseStream),
}

// 测试失败的连接不参与路由候选（判定见 ProviderConnection::is_test_failed）：
// 注册表精确匹配、裸模型名匹配、别名/路由配置目标、auto 自动路由、
// 紧急故障转移与粘性会话一律跳过，直至重新测试通过后自动恢复。

/// 代理引擎
///
/// 核心代理逻辑入口，持有执行器工厂与重试策略，
/// 负责将请求路由到上游提供商并处理重试、熔断与用量记录。
/// 实现 Clone 以便 Tauri IPC 命令把引擎克隆出读锁后异步执行
///（parking_lot 读锁守卫非 Send，不能跨 await 持有）。
#[derive(Clone)]
pub struct ProxyEngine {
    /// 执行器工厂，按 API 格式创建对应执行器
    executor_factory: ExecutorFactory,
    /// 重试策略（最大 2 次重试，基础延迟 500ms）
    retry_policy: RetryPolicy,
}

impl ProxyEngine {
    /// 创建代理引擎
    ///
    /// 默认配置：最大重试 2 次，基础延迟 500 毫秒。
    pub fn new() -> Self {
        Self {
            executor_factory: ExecutorFactory::new(),
            retry_policy: RetryPolicy::new(2, 500),
        }
    }

    /// 处理入站代理请求
    ///
    /// 完整流程：API Key 鉴权 → 路由解析 → 带重试的上游执行 → 用量记录。
    /// 失败时记录错误用量条目。
    ///
    /// # 参数
    /// - `state`：应用全局状态
    /// - `request`：代理请求对象
    ///
    /// # 返回
    /// 成功时返回 `ProxyOutput`（流式或非流式），失败时返回 `AppError`
    pub async fn handle_request(
        &self,
        state: &dyn EngineContext,
        client: &awc::Client,
        request: ProxyRequest,
    ) -> Result<ProxyOutput> {
        let start = Instant::now();
        let mut request = request;
        let conn = db_core::get_conn(&state.db_pool())?;

        // API Key 鉴权
        if state.config().require_api_key {
            if let Some(ref api_key) = request.api_key {
                let key_record = db_api_keys::get_by_key(&conn, api_key)?;
                if key_record.is_none() {
                    return Err(AppError::Unauthorized("Invalid API key".into()));
                }
                let key_obj = key_record.unwrap();
                // 校验 key_permissions 表的 allow/deny 规则
                if !vortex_store::db::key_permissions::check_access(&conn, &key_obj.id, &request.model)? {
                    return Err(AppError::Unauthorized(
                        format!("Model '{}' is not allowed for this API key (permission denied)", request.model),
                    ));
                }
                // 校验 API Key 的模型白名单
                if let Some(allowed) = key_obj.allowed_models.as_array()
                    && !allowed.is_empty() {
                        let model_allowed = allowed.iter().any(|m| {
                            m.as_str().map(|s| request.model.starts_with(s)).unwrap_or(false)
                        });
                        if !model_allowed {
                            return Err(AppError::Unauthorized("Model not allowed for this API key".into()));
                        }
                    }
            } else {
                return Err(AppError::Unauthorized("API key required".into()));
            }
        }

        // Prompt 压缩：从 settings 读取压缩级别（fail-open + never-worse 保护）
        {
            let comp_config = {
                let pool = state.db_pool().clone();
                let level_str = tokio::task::spawn_blocking(move || -> String {
                    let Ok(conn) = vortex_store::db::core::get_conn(&pool) else { return "none".to_string() };
                    let val = vortex_store::db::settings::get(&conn, "settings", "general").unwrap_or(None);
                    // 未显式配置时默认不压缩：压缩会改写 tool 输出/长文本，对 Codex 等
                    // 编码代理是破坏性的（模型看不到文件内容 → 反复重读 → 空回复结束回合），
                    // 必须由用户在设置里主动开启。
                    val.as_ref()
                        .and_then(|v| v.get("compressionLevel"))
                        .and_then(|v| v.as_str())
                        .unwrap_or("none")
                        .to_string()
                }).await.unwrap_or_else(|_| "none".to_string());

                let level = match level_str.as_str() {
                    "minimal" => crate::proxy::prompt_compression::CompressionLevel::Minimal,
                    "aggressive" => crate::proxy::prompt_compression::CompressionLevel::Aggressive,
                    // "none" 及任何无法识别的历史/脏值都按不压缩处理（fail-safe），
                    // 避免未知配置意外落入会改写 tool 输出的压缩分支。
                    _ => crate::proxy::prompt_compression::CompressionLevel::None,
                };
                crate::proxy::prompt_compression::CompressionConfig {
                    enabled: level != crate::proxy::prompt_compression::CompressionLevel::None,
                    level,
                    ..Default::default()
                }
            };
            let original_messages = request.messages.clone();
            let (compressed, saved) = crate::proxy::prompt_compression::compress_messages(&request.messages, &comp_config);
            if saved > 0 {
                log::debug!("Prompt 压缩：节省 ~{} tokens", saved);
                // 存储原始内容到回忆系统（best-effort，失败不影响请求）
                let pool = state.db_pool().clone();
                let model = request.model.clone();
                tokio::task::spawn_blocking(move || {
                    let Ok(conn) = vortex_store::db::core::get_conn(&pool) else { return };
                    let content = serde_json::to_string(&original_messages).unwrap_or_default();
                    let hash = vortex_store::db::compressed_content::content_hash(&content);
                    let _ = vortex_store::db::compressed_content::store(
                        &conn, &hash, &content, saved, None, Some(&model),
                    );
                });
                request.messages = compressed;
                request.saved_tokens = saved;
            }
        }

        // 粘性会话：若请求携带 session_id 且有有效绑定，直接使用绑定的模型
        let session_id = request.extra.get("session_id").and_then(|v| v.as_str()).map(|s| s.to_string());
        if let Some(ref sid) = session_id
            && let Some((provider, model, connection_id)) = state.sticky_session().get(sid) {
                log::debug!("粘性会话 '{}' 命中：{}/{}/{:?}", sid, provider, model, connection_id);
                if let Some(def) = state.provider_registry().get(&provider) {
                    let connection = if let Some(ref cid) = connection_id {
                        db_providers::list_by_provider(&conn, &provider, &state.encryption_key())?
                            .into_iter()
                            .find(|c| c.id == *cid && !c.is_test_failed())
                    } else {
                        db_providers::list_by_provider(&conn, &provider, &state.encryption_key())?
                            .into_iter()
                            .find(|c| !c.is_test_failed())
                    };
                    if let Some(conn_obj) = connection {
                        let result = self
                            .handle_single_with_retry(state, client, &conn, &request, def, &conn_obj, &model, start, None, true, false)
                            .await;
                        match &result {
                            Ok(_) => {
                                state.sticky_session().set(sid, &provider, &model, Some(&conn_obj.id));
                            }
                            Err(e) => {
                                log::warn!("粘性会话 '{}' 绑定模型失败: {}，回退到正常路由", sid, e);
                                state.sticky_session().clear(sid);
                            }
                        }
                        if result.is_ok() {
                            return result;
                        }
                    }
                }
            }

        // 虚拟模型别名：检查请求模型是否匹配某个别名，若匹配则按 targets 顺序故障转移。
        // 查询含已停用条目：停用别名必须硬拒绝（404 model_not_found），
        // 不能坠入 resolve_route 的 default_model 兜底——否则请求仍会被
        // 静默路由到同一底层模型，表现为“停用后仍在使用”。
        if let Some(alias) = db_aliases::get_by_alias_include_inactive(&conn, &request.model)? {
            if !alias.is_active {
                log::warn!("模型别名 '{}' 已停用，拒绝请求", alias.alias);
                return Err(AppError::Routing(format!(
                    "Model '{}' is disabled (alias inactive)",
                    alias.alias
                )));
            }
            log::debug!("模型别名 '{}' 命中，共 {} 个目标", alias.alias, alias.targets.len());
            // 真实错误（上游/网络），优先返回给下游便于排查
            let mut last_err: Option<AppError> = None;
            // 熔断器名称：所有目标均因熔断不可用时，以熔断错误兜底（下游转友好提示）
            let mut last_circuit: Option<String> = None;
            for target in &alias.targets {
                let Some(def) = state.provider_registry().get(&target.provider) else {
                    log::warn!("别名 '{}' 目标 provider '{}' 未注册，跳过", alias.alias, target.provider);
                    continue;
                };
                // 查找连接：优先用 connection_id，否则取该 provider 的第一个活跃连接；
                // 测试失败的连接跳过（目标不可用，尝试下一个目标）
                let connection = if let Some(ref cid) = target.connection_id {
                    db_providers::list_by_provider(&conn, &target.provider, &state.encryption_key())?
                        .into_iter()
                        .find(|c| c.id == *cid && !c.is_test_failed())
                } else {
                    db_providers::list_by_provider(&conn, &target.provider, &state.encryption_key())?
                        .into_iter()
                        .find(|c| !c.is_test_failed())
                };
                let Some(conn_obj) = connection else {
                    log::warn!("别名 '{}' 目标 provider '{}' 无活跃连接，跳过", alias.alias, target.provider);
                    continue;
                };
                // 熔断快速失败：目标连接处于 Open 态时直接跳过，不再重置重试。
                // 熔断器在冷却期（默认 60s）后会自动转入 HalfOpen 放行探测请求，
                // 因此这里若执行 reset，会让熔断对别名目标彻底失效——此前正是因此
                // 导致每个请求都要完整重试一遍已确认故障的连接，长尾延迟显著。
                let breaker_name = format!("{}:{}", def.id, conn_obj.id);
                if !state.resilience_manager().is_available(&breaker_name) {
                    log::warn!(
                        "别名 '{}' 目标 {}/{} 熔断器打开，跳过（冷却后自动探测）",
                        alias.alias,
                        target.provider,
                        target.model
                    );
                    last_circuit = Some(breaker_name);
                    continue;
                }

                log::debug!("别名 '{}' 尝试目标 {}/{} (连接: {})", alias.alias, target.provider, target.model, conn_obj.name);
                let result = self
                    .handle_single_with_retry(state, client, &conn, &request, def, &conn_obj, &target.model, start, None, true, false)
                    .await;
                match result {
                    Ok(output) => {
                        log::debug!("别名 '{}' 目标 {}/{} 成功", alias.alias, target.provider, target.model);
                        return Ok(output);
                    }
                    Err(e) => {
                        let err_str = format!("{}", e);
                        log::warn!("别名 '{}' 目标 {}/{} 失败: {}，尝试下一个", alias.alias, target.provider, target.model, e);
                        let latency = start.elapsed().as_millis() as i64;
                        let entry = UsageEntry {
                            id: 0,
                            provider: Some(conn_obj.name.clone()),
                            model: Some(target.model.clone()),
                            connection_id: Some(conn_obj.id.clone()),
                            api_key_id: request.api_key.clone(),
                            api_key_name: None,
                            tokens_input: 0,
                            tokens_output: 0,
                            tokens_cache_read: 0,
                            tokens_cache_creation: 0,
                            tokens_reasoning: 0,
                            service_tier: "standard".to_string(),
                            status: "error".to_string(),
                            success: false,
                            error_code: Some(err_str),
                            latency_ms: Some(latency),
                            ttft_ms: None,
                            cost: 0.0,
                            usage_estimated: false,
                            saved_tokens: request.saved_tokens,
                            agent: request.agent.clone(),
                            timestamp: chrono::Utc::now().to_rfc3339(),
                        };
                        let _ = db_usage::record(&conn, &entry);
                        // 熔断快速失败仅记录名称；真实错误优先返回给下游（含上游错误透传）
                        if let AppError::CircuitOpen(ref name) = e {
                            last_circuit = Some(name.clone());
                        } else {
                            last_err = Some(e);
                        }
                    }
                }
            }
            // 错误优先级：真实错误 > 熔断（下游转友好提示）> 路由错误
            return Err(if let Some(e) = last_err {
                e
            } else if let Some(name) = last_circuit {
                AppError::CircuitOpen(name)
            } else {
                AppError::Routing(format!("All targets failed for alias '{}'", alias.alias))
            });
        }

        // auto 模型：按优先级遍历所有活跃连接与模型（大小写不敏感，兼容 Auto / AUTO 等写法）
        if request.model.trim().eq_ignore_ascii_case("auto") {
            return self.handle_auto_route(state, client, &conn, &request, start).await;
        }

        // 路由配置 profile：auto:<profile_name> 使用命名回退链
        if let Some(profile_name) = request.model.strip_prefix("auto:")
            && let Some(profile) = db_routing_profiles::get_by_name(&conn, profile_name)? {
                log::debug!("路由配置 '{}' 命中，共 {} 个目标", profile.name, profile.targets.len());
                let mut last_err: Option<AppError> = None;
                let mut last_circuit: Option<String> = None;
                for target in &profile.targets {
                    let Some(def) = state.provider_registry().get(&target.provider) else {
                        log::warn!("配置 '{}' 目标 provider '{}' 未注册，跳过", profile.name, target.provider);
                        continue;
                    };
                    let connection = if let Some(ref cid) = target.connection_id {
                        db_providers::list_by_provider(&conn, &target.provider, &state.encryption_key())?
                            .into_iter()
                            .find(|c| c.id == *cid && !c.is_test_failed())
                    } else {
                        db_providers::list_by_provider(&conn, &target.provider, &state.encryption_key())?
                            .into_iter()
                            .find(|c| !c.is_test_failed())
                    };
                    let Some(conn_obj) = connection else {
                        log::warn!("配置 '{}' 目标 provider '{}' 无活跃连接，跳过", profile.name, target.provider);
                        continue;
                    };
                    let breaker_name = format!("{}:{}", def.id, conn_obj.id);
                    if !state.resilience_manager().is_available(&breaker_name) {
                        log::warn!("配置 '{}' 目标 {}/{} 熔断器打开，跳过", profile.name, target.provider, target.model);
                        last_circuit = Some(breaker_name);
                        continue;
                    }
                    log::debug!("配置 '{}' 尝试目标 {}/{}", profile.name, target.provider, target.model);
                    let result = self
                        .handle_single_with_retry(state, client, &conn, &request, def, &conn_obj, &target.model, start, None, true, false)
                        .await;
                    match result {
                        Ok(output) => {
                            log::debug!("配置 '{}' 目标 {}/{} 成功", profile.name, target.provider, target.model);
                            if let Some(ref sid) = session_id {
                                state.sticky_session().set(sid, &target.provider, &target.model, Some(&conn_obj.id));
                            }
                            return Ok(output);
                        }
                        Err(e) => {
                            log::warn!("配置 '{}' 目标 {}/{} 失败: {}，尝试下一个", profile.name, target.provider, target.model, e);
                            if let AppError::CircuitOpen(ref name) = e {
                                last_circuit = Some(name.clone());
                            } else {
                                last_err = Some(e);
                            }
                        }
                    }
                }
                return Err(if let Some(e) = last_err {
                    e
                } else if let Some(name) = last_circuit {
                    AppError::CircuitOpen(name)
                } else {
                    AppError::Routing(format!("All targets failed for profile '{}'", profile.name))
                });
            }

        // 路由解析：找到提供商定义、活跃连接与实际模型名
        // 传入熔断器管理器，使路由解析感知熔断状态，优先选择可用连接
        let (provider_def, connection, model) =
            self.resolve_route(&conn, &state.provider_registry(), &request, &state.encryption_key(), state.resilience_manager())?;

        let conn_obj = connection.ok_or_else(|| AppError::Provider("No active connection".into()))?;

        // 单模型系统：全系统仅此一个可用模型（同名模型挂多把 key 仍算一个）时，
        // 一次请求失败不直接透传终端——没有备选可切换，放宽重试条件
        // （除 400 外的错误均重试满 3 次），全部失败才返回错误；
        // 失败也不记录熔断，熔断只会挡住唯一的模型（与 auto 单候选豁免一致）
        let single_model = Self::is_single_model_system(
            &state.provider_registry(),
            &conn,
            &state.encryption_key(),
            &model,
        );

        // 带重试与熔断的上游执行
        let result = self
            .handle_single_with_retry(state, client, &conn, &request, &provider_def, &conn_obj, &model, start, None, !single_model, single_model)
            .await;

        // 失败时记录错误用量
        match &result {
            Ok(_) => {
                if let Some(ref sid) = session_id {
                    state.sticky_session().set(sid, &provider_def.id, &model, Some(&conn_obj.id));
                }
            }
            Err(e) => {
                let latency = start.elapsed().as_millis() as i64;
                let entry = UsageEntry {
                    id: 0,
                    provider: Some(conn_obj.name.clone()),
                    model: Some(model.clone()),
                    connection_id: Some(conn_obj.id.clone()),
                    api_key_id: request.api_key.clone(),
                    api_key_name: None,
                    tokens_input: 0,
                    tokens_output: 0,
                    tokens_cache_read: 0,
                    tokens_cache_creation: 0,
                    tokens_reasoning: 0,
                    service_tier: "standard".to_string(),
                    status: "error".to_string(),
                    success: false,
                    error_code: Some(format!("{}", e)),
                    latency_ms: Some(latency),
                    ttft_ms: None,
                    cost: 0.0,
                    usage_estimated: false,
                    saved_tokens: request.saved_tokens,
                    agent: request.agent.clone(),
                    timestamp: chrono::Utc::now().to_rfc3339(),
                };
                let _ = db_usage::record(&conn, &entry);
            }
        }

        // 可转移错误：在 10 秒预算内后台寻找可用模型（紧急故障转移），
        // 找到则直接返回结果；转移失败仍返回原始错误（比“所有候选失败”更有排查价值）
        if let Err(ref e) = result
            && Self::is_failoverable(e)
        {
            log::warn!(
                "模型 {}/{} 上游失败（{}），启动紧急故障转移",
                provider_def.id, model, e
            );
            if let Ok(output) = self
                .handle_emergency_failover(
                    state, client, &conn, &request, &provider_def, &conn_obj, &model,
                    session_id.as_deref(), start,
                )
                .await
            {
                return Ok(output);
            }
        }

        result
    }

    /// 路由解析：根据请求模型名找到对应的提供商定义与活跃连接
    ///
    /// 解析策略：
    /// 1. 优先通过注册表精确匹配模型名（`provider/model` / 别名前缀格式）
    /// 2. 裸模型名在所有活跃连接挂载的模型（含 default_model 回退）中精确匹配
    /// 3. 仍未匹配时回退到配置了默认模型的活跃连接
    /// 4. 连接选择时感知熔断器状态，优先选择熔断器可用（非 Open 态）的连接，
    ///    避免每次请求都先撞一次已确认故障的连接
    ///
    /// # 参数
    /// - `conn`：数据库连接
    /// - `registry`：提供商注册表
    /// - `request`：代理请求
    /// - `enc_key`：加密密钥（用于解密连接凭证）
    /// - `resilience`：熔断器管理器（用于感知连接健康状态）
    ///
    /// # 返回
    /// `(提供商定义, 活跃连接, 实际模型名)`
    fn resolve_route(
        &self,
        conn: &rusqlite::Connection,
        registry: &ProviderRegistry,
        request: &ProxyRequest,
        enc_key: &[u8],
        resilience: &ResilienceManager,
    ) -> Result<(crate::providers::types::ProviderDef, Option<vortex_store::db::models::ProviderConnection>, String)> {
        // 优先通过注册表精确匹配
        if let Some((provider_id, def, model)) = registry.resolve_model_provider(&request.model) {
            // 测试失败的连接不参与候选（list_by_provider 已过滤禁用连接）
            let connections: Vec<_> = db_providers::list_by_provider(conn, &provider_id, enc_key)?
                .into_iter()
                .filter(|c| !c.is_test_failed())
                .collect();
            // 优先选择 models 列表包含该模型的连接，回退到第一个活跃连接
            // 同一组候选内先挑熔断器可用的连接：同时检查连接级与模型级熔断器，
            // 跳过已确认故障的连接/模型组合，全部熔断时仍按原顺序兜底
            // （后续执行层会给 CircuitOpen 快速失败，再由紧急故障转移接管）
            let conn_ok = |c: &vortex_store::db::models::ProviderConnection| {
                resilience.is_available(&format!("{}:{}", def.id, c.id))
                    && resilience.is_available(&format!("{}:{}:{}", def.id, c.id, model))
            };
            let connection = connections
                .iter()
                .filter(|c| {
                    c.models
                        .as_ref()
                        .is_some_and(|models| models.iter().any(|m| m.id == model))
                })
                .find(|c| conn_ok(c))
                .or_else(|| connections.iter().find(|c| conn_ok(c)))
                .or_else(|| connections.first())
                .cloned();
            return Ok((def.clone(), connection, model));
        }

        // 裸模型名（无提供商前缀）：先在所有活跃连接挂载的模型中精确匹配，
        // 命中则路由到挂载该模型的连接。避免用户显式指定的模型 ID（如
        // xing4.1-preview）坠入下方 default_model 兜底，被静默路由到另一
        // 连接的默认模型——表现为"指定了模型却仍像走 auto 一样乱选"。
        {
            let all_active = db_providers::list_all_active(conn, enc_key)?;
            // (连接, 挂载模型 ID) 候选；list_all_active 已按优先级降序；
            // 测试失败的连接跳过，避免用户已确认故障的连接继续被路由
            let candidates: Vec<(vortex_store::db::models::ProviderConnection, String)> = all_active
                .into_iter()
                .filter(|c| !c.is_test_failed())
                .filter_map(|c| {
                    let ids: Vec<String> = match &c.models {
                        Some(list) if !list.is_empty() => list.iter().map(|m| m.id.clone()).collect(),
                        _ => c.default_model.clone().map(|m| vec![m]).unwrap_or_default(),
                    };
                    let hit = ids.into_iter().find(|id| id.eq_ignore_ascii_case(&request.model))?;
                    Some((c, hit))
                })
                .collect();
            // 同组候选内先挑熔断器可用的连接（连接级 + 模型级），全部熔断时按序兜底
            if let Some((conn_obj, model)) = candidates
                .iter()
                .find(|(c, m)| {
                    resilience.is_available(&format!("{}:{}", c.provider, c.id))
                        && resilience.is_available(&format!("{}:{}:{}", c.provider, c.id, m))
                })
                .or_else(|| candidates.first())
                && let Some(def) = registry.get(&conn_obj.provider) {
                    log::debug!(
                        "模型 '{}' 命中连接 '{}' 挂载的模型 '{}'，直连该连接",
                        request.model,
                        conn_obj.name,
                        model
                    );
                    return Ok((def.clone(), Some(conn_obj.clone()), model.clone()));
                }
        }

        // 模型名无法解析（如 Claude Code 发送的 claude-sonnet-4 等原生模型名）：
        // 回退到配置了默认模型的活跃连接（借鉴 relay-rs 的默认模型回退）
        for def in registry.list() {
            let connections = db_providers::list_by_provider(conn, &def.id, enc_key)?;
            if let Some(c) = connections.iter().find(|c| {
                c.default_model.as_deref().is_some_and(|m| !m.is_empty())
                    && !c.is_test_failed()
                    && resilience.is_available(&format!("{}:{}", def.id, c.id))
            }) {
                let model = c.default_model.clone().unwrap_or_default();
                log::warn!(
                    "Model '{}' cannot be resolved, falling back to default model '{}/{}' (connection: {})",
                    request.model,
                    def.id,
                    model,
                    c.name
                );
                return Ok((def.clone(), Some(c.clone()), model));
            }
        }

        Err(AppError::Routing(format!("Cannot resolve model: {}", request.model)))
    }

    /// auto 模型路由：按优先级遍历所有活跃连接与模型
    ///
    /// 当请求模型为 `auto` 时，查询所有活跃连接（按优先级降序），
    /// 遍历每个连接的模型列表，检查熔断器状态后依次尝试。
    /// 第一个模型失败自动切换下一个，直到某个模型成功返回内容；
    /// 整体时间预算自请求开始最高 15 秒（剩余不足一次尝试保底时间时
    /// 不再启动新尝试，单次执行以剩余预算为超时上限）。
    /// 失败的模型使用 auto 专用熔断器标记：单次失败即熔断，
    /// 冷静期 600 秒（10 分钟）内直接跳过，冷却后半开探测恢复。
    /// 例外：仅有一个候选模型时不进冷静期——没有备选可切换，
    /// 熔断只会挡住唯一的模型，每次请求保持正常重试。
    ///
    /// # 参数
    /// - `state`：应用全局状态
    /// - `client`：HTTP 客户端
    /// - `conn`：数据库连接
    /// - `request`：代理请求
    /// - `start`：请求起始时间
    /// 计算被停用映射排除的 (provider, model) 集合。
    ///
    /// 语义：模型映射（别名）是用户对"该模型是否可用"的意图表达——
    /// 某 (provider, model) 只要还被任何**启用**映射引用就保持可用；
    /// 仅当引用它的映射**全部停用**时才从 auto / 紧急故障转移候选中剔除。
    /// 不影响显式模型名请求与启用映射自身的目标遍历顺序。
    fn auto_excluded_pairs(
        aliases: &[vortex_store::db::models::ModelAlias],
    ) -> std::collections::HashSet<(String, String)> {
        let mut active: std::collections::HashSet<(String, String)> = std::collections::HashSet::new();
        let mut inactive: std::collections::HashSet<(String, String)> = std::collections::HashSet::new();
        for alias in aliases {
            for t in &alias.targets {
                let key = (t.provider.clone(), t.model.clone());
                if alias.is_active {
                    active.insert(key);
                } else {
                    inactive.insert(key);
                }
            }
        }
        inactive.difference(&active).cloned().collect()
    }

    async fn handle_auto_route(
        &self,
        state: &dyn EngineContext,
        client: &awc::Client,
        conn: &rusqlite::Connection,
        request: &ProxyRequest,
        start: Instant,
    ) -> Result<ProxyOutput> {
        // auto 整体时间预算：自请求开始最高 15 秒，
        // 预算内按候选顺序尝试，预算耗尽返回最后错误
        const AUTO_BUDGET_SECS: u64 = 15;
        // 预算剩余不足一次尝试的保底时间时不再启动新尝试
        const MIN_ATTEMPT_SECS: u64 = 2;
        let deadline = start + std::time::Duration::from_secs(AUTO_BUDGET_SECS);

        // 查询所有活跃连接（已按 priority DESC 排序），排除网页版账号（web 格式）连接：
        // 网页会话有副作用（重试会往网页会话重复提问）、响应慢且多为登录态/风控问题，
        // 不参与 auto 自动路由；网页版模型仍可通过显式模型名（如 doubao）或模型映射使用
        let all_connections: Vec<_> = db_providers::list_all_active(conn, &state.encryption_key())?
            .into_iter()
            // 测试失败的连接不参与 auto 自动路由
            .filter(|c| !c.is_test_failed())
            .filter(|c| {
                state.provider_registry().get(&c.provider)
                    .map(|def| def.api_format != "web")
                    .unwrap_or(true) // 未注册 provider 交由后续候选循环跳过并告警
            })
            .collect();
        if all_connections.is_empty() {
            return Err(AppError::Routing(
                "No active connections for auto routing (web providers excluded)".into(),
            ));
        }

        // 读取 auto 路由策略：model-first（模型优先）或 provider-first（提供方优先，默认）
        let auto_strategy = db_settings::get(conn, "settings", "general")
            .ok()
            .flatten()
            .and_then(|s| s.get("autoRouteStrategy").and_then(|v| v.as_str()).map(|s| s.to_string()))
            .unwrap_or_else(|| "provider-first".to_string());

        log::debug!("auto 路由：共 {} 个活跃连接，策略: {}", all_connections.len(), auto_strategy);

        // 模型映射（别名）停用的目标不参与 auto 候选：否则映射关闭后
        // provider-first 仍会尝试其底层模型，表现为"停用后还在用"。
        // 只要 (provider, model) 还被任何启用映射引用就保持可用。
        let aliases = db_aliases::list(conn).unwrap_or_default();
        let excluded = Self::auto_excluded_pairs(&aliases);
        if !excluded.is_empty() {
            log::debug!("auto 路由：{} 个 (provider, model) 因映射停用被排除", excluded.len());
        }

        // 收集所有候选 (connection_index, model)
        let mut candidates: Vec<(usize, String)> = Vec::new();

        if auto_strategy == "model-first" {
            // 模型优先：按模型映射（alias targets）顺序收集候选，同模型内按连接优先级排序
            let aliases = &aliases;
            let mut seen: std::collections::HashSet<(String, String)> = std::collections::HashSet::new();
            for alias in aliases.iter() {
                if !alias.is_active { continue; }
                for target in &alias.targets {
                    // 找到匹配的连接（按 connection_id 精确匹配，或按 provider+model 模糊匹配）
                    let mut matching: Vec<(usize, String)> = Vec::new();
                    for (ci, c) in all_connections.iter().enumerate() {
                        if c.provider != target.provider { continue; }
                        let models: Vec<String> = match &c.models {
                            Some(list) if !list.is_empty() => list.iter().map(|m| m.id.clone()).collect(),
                            _ => c.default_model.clone().map(|m| vec![m]).unwrap_or_default(),
                        };
                        for m in &models {
                            if m != &target.model { continue; }
                            if let Some(ref cid) = target.connection_id {
                                if &c.id != cid { continue; }
                            }
                            let key = (c.id.clone(), m.clone());
                            if seen.insert(key) {
                                matching.push((ci, m.clone()));
                            }
                        }
                    }
                    // 同模型内按连接优先级排序（priority DESC）
                    matching.sort_by(|a, b| {
                        all_connections[b.0].priority.cmp(&all_connections[a.0].priority)
                    });
                    candidates.extend(matching);
                }
            }
            // 若模型映射未覆盖任何候选，回退到提供方优先
            if candidates.is_empty() {
                for (ci, connection) in all_connections.iter().enumerate() {
                    let models: Vec<String> = match &connection.models {
                        Some(list) if !list.is_empty() => list.iter().map(|m| m.id.clone()).collect(),
                        _ => connection.default_model.clone().map(|m| vec![m]).unwrap_or_default(),
                    };
                    for model in models {
                        candidates.push((ci, model));
                    }
                }
            }
        } else {
            // 提供方优先（默认）：按连接 priority DESC 遍历，每连接内遍历模型
            for (ci, connection) in all_connections.iter().enumerate() {
                let models: Vec<String> = match &connection.models {
                    Some(list) if !list.is_empty() => list.iter().map(|m| m.id.clone()).collect(),
                    _ => connection.default_model.clone().map(|m| vec![m]).unwrap_or_default(),
                };
                for model in models {
                    candidates.push((ci, model));
                }
            }
        }

        // 应用停用映射排除（对两种策略与回退路径统一生效）
        if !excluded.is_empty() {
            let before = candidates.len();
            candidates.retain(|(ci, model)| {
                let c = &all_connections[*ci];
                !excluded.contains(&(c.provider.clone(), model.clone()))
            });
            if candidates.len() != before {
                log::debug!("auto 路由：剔除停用映射候选 {} 个（剩余 {}）", before - candidates.len(), candidates.len());
            }
        }
        if candidates.is_empty() {
            return Err(AppError::Routing(
                "No auto candidates: all mounted models are excluded by disabled model mappings".into(),
            ));
        }

        // 单模型豁免冷静期：按"可用模型"去重计数（同一模型配多个连接/多把 key
        // 仍算一个模型），仅当所有可用模型总共只有一个时，失败不进入熔断冷静期
        // ——没有其他模型可切换，冷静期只会挡住唯一的模型，每次请求保持正常重试。
        // 多个模型时维持原有行为：失败模型冷静期（auto 专用 600s）内被跳过，
        // 请求自动切换到其他候选模型。
        let distinct_models: std::collections::HashSet<&String> =
            candidates.iter().map(|(_, m)| m).collect();
        let single_model = distinct_models.len() == 1;

        // 终端粘性（轮循式粘合）：同一终端（agent 指纹，如 zcode/codex）的
        // auto 请求优先复用上次成功的模型，保持终端会话连续性。
        // 失败时在粘性模型上重试（STICKY_RETRIES 次），全部失败才回退
        // bandit 排序，并熔断（封冻）该模型；成功则刷新绑定。
        if let Some(ref agent) = request.agent
            && let Some((last_provider, last_model, last_conn_id)) = state.agent_sticky().get(agent)
        {
            // 粘性模型失败后的重试次数（不含首次尝试）
            const STICKY_RETRIES: u32 = 3;
            for (ci, model) in &candidates {
                let pconn = &all_connections[*ci];
                if pconn.provider != last_provider || model != &last_model {
                    continue;
                }
                if let Some(ref cid) = last_conn_id
                    && &pconn.id != cid {
                        continue;
                }
                let Some(provider_def) = state.provider_registry().get(&pconn.provider) else {
                    break;
                };
                // 粘性候选正被其他智能体占用时避让，回退 bandit 排序（软避让，保留绑定）
                let occ_key = format!("{}:{}:{}", pconn.provider, pconn.id, model);
                if state.occupancy().busy_by_others(&occ_key, request.agent.as_deref()) {
                    log::debug!(
                        "终端粘性：{}/{} 正被其他智能体使用，本轮避让（保留绑定）",
                        last_provider, last_model
                    );
                    break;
                }
                let breaker_name = format!("{}:{}", provider_def.id, pconn.id);
                let auto_model_breaker = format!("auto:{}:{}:{}", provider_def.id, pconn.id, model);
                if !state.resilience_manager().is_available(&breaker_name)
                    || !state.resilience_manager().is_available(&auto_model_breaker)
                {
                    log::debug!(
                        "终端粘性：上次模型 {}/{}/{} 熔断中，清除绑定并回退 bandit 排序",
                        last_provider, pconn.name, last_model
                    );
                    state.agent_sticky().clear(agent);
                    break;
                }
                log::debug!(
                    "终端粘性：{} 优先尝试上次成功的 {}/{}/{}",
                    agent, last_provider, pconn.name, last_model
                );
                let mut sticky_failed = false;
                for attempt in 0..=STICKY_RETRIES {
                    // 时间预算检查：剩余不足一次尝试的保底时间时停止重试
                    if Instant::now() + std::time::Duration::from_secs(MIN_ATTEMPT_SECS) >= deadline {
                        log::warn!(
                            "终端粘性：时间预算即将耗尽，停止重试 {}/{}",
                            last_provider, last_model
                        );
                        break;
                    }
                    // 首次尝试后按指数退避重试
                    if attempt > 0 {
                        let delay = self.retry_policy.delay_for_attempt(attempt - 1);
                        if Instant::now() + delay >= deadline {
                            log::warn!(
                                "终端粘性：剩余时间预算不足退避重试，停止重试 {}/{}",
                                last_provider, last_model
                            );
                            break;
                        }
                        tokio::time::sleep(delay).await;
                        log::debug!(
                            "终端粘性：第 {}/{} 次重试 {}/{}/{}",
                            attempt, STICKY_RETRIES, last_provider, pconn.name, last_model
                        );
                    }
                    let result = self
                        .handle_single_with_retry(state, client, conn, request, provider_def, pconn, model.as_str(), start, Some(deadline), !single_model, false)
                        .await;
                    match result {
                        Ok(output) => {
                            let latency_ms = start.elapsed().as_millis() as f64;
                            state.bandit_router().record_success(&pconn.provider, model.as_str(), Some(&pconn.id), latency_ms);
                            // 成功回写 auto 熔断器：半开态连续成功 3 次完全恢复
                            state.resilience_manager().record_success(&auto_model_breaker);
                            // 刷新终端粘性绑定：下一轮直接复用该模型
                            state.agent_sticky().set(agent, &pconn.provider, model.as_str(), Some(&pconn.id));
                            log::debug!(
                                "终端粘性：{} 成功 {}/{}/{}（第 {} 次尝试）",
                                agent, last_provider, pconn.name, last_model, attempt + 1
                            );
                            return Ok(output);
                        }
                        Err(e) => {
                            log::warn!(
                                "终端粘性：{}/{} 第 {}/{} 次尝试失败: {}",
                                agent, model, attempt + 1, STICKY_RETRIES + 1, e
                            );
                            // 与主候选循环对齐：记录错误用量条目，保证统计可见
                            let err_str = format!("{}", e);
                            let latency = start.elapsed().as_millis() as i64;
                            let entry = UsageEntry {
                                id: 0,
                                provider: Some(pconn.name.clone()),
                                model: Some(model.to_string()),
                                connection_id: Some(pconn.id.clone()),
                                api_key_id: request.api_key.clone(),
                                api_key_name: None,
                                tokens_input: 0,
                                tokens_output: 0,
                                tokens_cache_read: 0,
                                tokens_cache_creation: 0,
                                tokens_reasoning: 0,
                                service_tier: "standard".to_string(),
                                status: "error".to_string(),
                                success: false,
                                error_code: Some(err_str),
                                latency_ms: Some(latency),
                                ttft_ms: None,
                                cost: 0.0,
                                usage_estimated: false,
                                saved_tokens: request.saved_tokens,
                                agent: request.agent.clone(),
                                timestamp: chrono::Utc::now().to_rfc3339(),
                            };
                            let _ = db_usage::record(conn, &entry);
                            // 熔断打开（重试期间被其他请求触发）时继续重试无意义
                            if matches!(e, AppError::CircuitOpen(_)) {
                                break;
                            }
                            sticky_failed = true;
                        }
                    }
                }
                // 粘性模型重试耗尽：清除绑定、封冻（熔断）该模型，回退 bandit 排序
                if sticky_failed {
                    log::warn!(
                        "终端粘性：{}/{} 重试 {} 次仍失败，封冻该模型并回退 bandit 排序",
                        last_provider, last_model, STICKY_RETRIES
                    );
                    state.agent_sticky().clear(agent);
                    state.bandit_router().record_failure(&pconn.provider, model.as_str(), Some(&pconn.id));
                    // 粘性重试已消耗完重试额度：单次失败即熔断，10 分钟内直接跳过
                    // （单模型豁免：唯一可用模型不进冷静期，保持下次请求正常重试）
                    if !single_model {
                        state.resilience_manager().record_failure_cfg(&auto_model_breaker, 1, 600);
                    }
                }
                break;
            }
        }

        // 用 bandit 评分排序候选
        let bandit_keys: Vec<(String, String, Option<String>)> = candidates
            .iter()
            .map(|(ci, model)| {
                let conn = &all_connections[*ci];
                (conn.provider.clone(), model.clone(), Some(conn.id.clone()))
            })
            .collect();
        let ranked_indices = state.bandit_router().rank_candidates(&bandit_keys);

        // 跨智能体软避让：被其他智能体占用的候选稳定后移（保持 bandit 相对顺序），
        // 全部被占用时仍按序尝试，不拒绝服务
        let ranked_indices = if request.agent.is_some() {
            let me = request.agent.as_deref();
            let mut ordered = ranked_indices;
            ordered.sort_by_key(|&idx| {
                let (ci, model) = &candidates[idx];
                let c = &all_connections[*ci];
                let key = format!("{}:{}:{}", c.provider, c.id, model);
                usize::from(state.occupancy().busy_by_others(&key, me))
            });
            ordered
        } else {
            ranked_indices
        };

        let mut last_err: Option<AppError> = None;
        let mut last_circuit: Option<String> = None;

        for &idx in &ranked_indices {
            let (ci, model) = &candidates[idx];
            let connection = &all_connections[*ci];

            // 时间预算检查：剩余不足一次尝试的保底时间时停止尝试
            if Instant::now() + std::time::Duration::from_secs(MIN_ATTEMPT_SECS) >= deadline {
                log::warn!(
                    "auto: 时间预算（{}s）即将耗尽，停止尝试剩余候选",
                    AUTO_BUDGET_SECS
                );
                break;
            }

            // 获取提供商定义
            let Some(provider_def) = state.provider_registry().get(&connection.provider) else {
                log::warn!("auto: provider '{}' 未注册，跳过连接 {}", connection.provider, connection.name);
                continue;
            };

            // 连接级熔断器检查
            // 单模型豁免：唯一候选被熔断跳过等于整体拒绝服务（0 次尝试），
            // 放行由 handle_single_with_retry 重试；多候选时维持快速失败
            let breaker_name = format!("{}:{}", provider_def.id, connection.id);
            if !single_model
                && !state.resilience_manager().is_available(&breaker_name)
            {
                log::warn!("auto: 连接级熔断器打开，跳过 {}/{}", provider_def.id, connection.name);
                last_circuit = Some(breaker_name);
                continue;
            }

            // 模型级熔断器检查（auto 专用，单次失败即熔断，冷静期 600 秒；单模型豁免同上）
            let auto_model_breaker = format!("auto:{}:{}:{}", provider_def.id, connection.id, model);
            if !single_model
                && !state.resilience_manager().is_available(&auto_model_breaker)
            {
                log::warn!("auto: 模型熔断器打开，跳过 {}/{}/{}", provider_def.id, connection.name, model);
                last_circuit = Some(auto_model_breaker);
                continue;
            }

            log::debug!("auto: 尝试 {}/{}/{} (连接: {}, 优先级: {})",
                provider_def.id, model, connection.name, connection.id, connection.priority);

            let result = self
                .handle_single_with_retry(state, client, conn, request, provider_def, connection, model.as_str(), start, Some(deadline), !single_model, single_model)
                .await;

            match result {
                Ok(output) => {
                    let latency_ms = start.elapsed().as_millis() as f64;
                    state.bandit_router().record_success(
                        &connection.provider, model.as_str(), Some(&connection.id), latency_ms,
                    );
                    // 成功回写 auto 熔断器：半开态连续成功 3 次完全恢复
                    state.resilience_manager().record_success(&auto_model_breaker);
                    // 记录终端粘性绑定：该终端下一轮 auto 请求直接复用此模型
                    if let Some(ref agent) = request.agent {
                        state
                            .agent_sticky()
                            .set(agent, &connection.provider, model.as_str(), Some(&connection.id));
                    }
                    log::debug!("auto: 成功 {}/{}/{}", provider_def.id, connection.name, model);
                    return Ok(output);
                }
                Err(e) => {
                    let err_str = format!("{}", e);
                    log::warn!("auto: {}/{}/{} 失败: {}，尝试下一个", provider_def.id, connection.name, model, e);
                    state.bandit_router().record_failure(
                        &connection.provider, model.as_str(), Some(&connection.id),
                    );

                    // 记录用量错误条目
                    let latency = start.elapsed().as_millis() as i64;
                    let entry = UsageEntry {
                        id: 0,
                        provider: Some(connection.name.clone()),
                        model: Some(model.to_string()),
                        connection_id: Some(connection.id.clone()),
                        api_key_id: request.api_key.clone(),
                        api_key_name: None,
                        tokens_input: 0,
                        tokens_output: 0,
                        tokens_cache_read: 0,
                        tokens_cache_creation: 0,
                        tokens_reasoning: 0,
                        service_tier: "standard".to_string(),
                        status: "error".to_string(),
                        success: false,
                        error_code: Some(err_str),
                        latency_ms: Some(latency),
                        ttft_ms: None,
                        cost: 0.0,
                        usage_estimated: false,
                        saved_tokens: request.saved_tokens,
                        agent: request.agent.clone(),
                        timestamp: chrono::Utc::now().to_rfc3339(),
                    };
                    let _ = db_usage::record(conn, &entry);

                    // 模型级熔断：auto 专用，单次失败即熔断、冷静期 600 秒（10 分钟，比普通模型级 60 秒更长）
                    if let AppError::CircuitOpen(ref name) = e {
                        last_circuit = Some(name.clone());
                    } else {
                        // 非熔断错误也记录到 auto 专用熔断器：单次失败即标记，10 分钟内直接跳过
                        // （单模型豁免：唯一可用模型不进冷静期，每次请求保持正常重试）
                        if !single_model {
                            state.resilience_manager().record_failure_cfg(&auto_model_breaker, 1, 600);
                        }
                        last_err = Some(e);
                    }
                }
            }
        }

        // 所有候选均失败或时间预算耗尽
        Err(if let Some(e) = last_err {
            e
        } else if let Some(name) = last_circuit {
            AppError::CircuitOpen(name)
        } else {
            AppError::Routing(format!(
                "All candidates failed for auto routing (budget {}s)",
                AUTO_BUDGET_SECS
            ))
        })
    }

    /// 判断错误是否值得做紧急故障转移
    ///
    /// 上游错误（非 400 的 4xx 与 5xx）、网络错误、熔断、路由失败可转移；
    /// 请求参数错误（换模型大概率同样失败）与网关鉴权失败（与上游无关）不转移。
    fn is_failoverable(e: &AppError) -> bool {
        match e {
            AppError::Upstream { status, .. } => *status != 400,
            AppError::Provider(_)
            | AppError::Http(_)
            | AppError::CircuitOpen(_)
            | AppError::Routing(_) => true,
            _ => false,
        }
    }

    /// 检测全系统是否仅有一个可用模型
    ///
    /// 遍历所有活跃连接（排除测试失败与网页版连接——网页会话有副作用、
    /// 响应慢，不作为可切换备选计数），按模型名去重统计可用模型；
    /// 同名模型挂多个连接（多把 key）仍算一个模型。
    /// 仅当恰好一个可用模型且与本次请求解析到的模型一致时返回 `true`，
    /// 此时失败没有备选可切换，调用方应放宽重试条件再返回错误。
    fn is_single_model_system(
        registry: &ProviderRegistry,
        conn: &rusqlite::Connection,
        enc_key: &[u8],
        model: &str,
    ) -> bool {
        let Ok(all_active) = db_providers::list_all_active(conn, enc_key) else {
            return false;
        };
        let mut models: std::collections::HashSet<String> = std::collections::HashSet::new();
        for c in all_active {
            // 测试失败的连接不可用，其挂载模型不参与计数
            if c.is_test_failed() {
                continue;
            }
            // 网页版连接不作为可切换备选（与 auto 路由排除口径一致）
            if registry
                .get(&c.provider)
                .map(|def| def.api_format == "web")
                .unwrap_or(false)
            {
                continue;
            }
            match &c.models {
                Some(list) if !list.is_empty() => {
                    for m in list {
                        models.insert(m.id.clone());
                    }
                }
                _ => {
                    if let Some(m) = &c.default_model {
                        models.insert(m.clone());
                    }
                }
            }
        }
        models.len() == 1
            && models
                .iter()
                .next()
                .is_some_and(|m| m.eq_ignore_ascii_case(model))
    }

    /// 显式模型失败后的紧急故障转移：在时间预算内自动寻找其他可用模型
    ///
    /// 与 auto 路由的区别：这是对"调用方显式指定模型"失败后的兜底——不再把
    /// 上游错误直接抛回，而是后台遍历其余候选（bandit 排序 + 占用避让），
    /// 成功后直接返回结果。10 秒预算耗尽或候选耗尽时放弃，由调用方返回
    /// 原始错误（比"所有候选失败"更有排查价值）。
    /// 与 auto 路由一致，排除网页版账号（web 格式）连接：网页会话响应慢，
    /// 10 秒转移预算内大概率超时，避免烧光紧急转移预算。
    // 各参数承担独立职责（状态/客户端/连接/请求/失败目标/会话），拆分结构体收益有限。
    #[allow(clippy::too_many_arguments)]
    async fn handle_emergency_failover(
        &self,
        state: &dyn EngineContext,
        client: &awc::Client,
        conn: &rusqlite::Connection,
        request: &ProxyRequest,
        failed_def: &crate::providers::types::ProviderDef,
        failed_conn: &vortex_store::db::models::ProviderConnection,
        failed_model: &str,
        session_id: Option<&str>,
        start: Instant,
    ) -> Result<ProxyOutput> {
        const FAILOVER_BUDGET_SECS: u64 = 10;
        // 预算剩余不足一次尝试的保底时间时不再启动新尝试
        const MIN_ATTEMPT_SECS: u64 = 2;
        let deadline = Instant::now() + std::time::Duration::from_secs(FAILOVER_BUDGET_SECS);

        // 收集所有活跃连接的全部模型候选，排除刚失败过的组合；
        // 排除网页版账号（web 格式）连接，避免慢速网页会话烧光 10 秒转移预算；
        // 测试失败的连接同样不参与紧急故障转移（用户已确认不可用）
        let all_connections: Vec<_> = db_providers::list_all_active(conn, &state.encryption_key())?
            .into_iter()
            .filter(|c| !c.is_test_failed())
            .filter(|c| {
                state.provider_registry().get(&c.provider)
                    .map(|def| def.api_format != "web")
                    .unwrap_or(true) // 未注册 provider 交由后续循环跳过
            })
            .collect();
        let mut candidates: Vec<(usize, String)> = Vec::new();
        for (ci, connection) in all_connections.iter().enumerate() {
            let models: Vec<String> = match &connection.models {
                Some(list) if !list.is_empty() => list.iter().map(|m| m.id.clone()).collect(),
                _ => connection.default_model.clone().map(|m| vec![m]).unwrap_or_default(),
            };
            for model in models {
                if connection.id == failed_conn.id && model == failed_model {
                    continue;
                }
                candidates.push((ci, model));
            }
        }
        // 停用映射的目标同样不参与紧急故障转移（与 auto 路由同一语义）
        let excluded = Self::auto_excluded_pairs(&db_aliases::list(conn).unwrap_or_default());
        if !excluded.is_empty() {
            candidates.retain(|(ci, model)| {
                let c = &all_connections[*ci];
                !excluded.contains(&(c.provider.clone(), model.clone()))
            });
        }
        if candidates.is_empty() {
            return Err(AppError::Routing("no failover candidates".into()));
        }

        // 确定性排序 + bandit 作为次要因子：
        // 主排序按 provider 名称 + 模型名，保证同模型名始终路由到同一 provider
        // Bandit 评分仅当 provider+model 完全相同时才作为 tiebreaker
        candidates.sort_by(|a, b| {
            let (ci_a, model_a) = a;
            let (ci_b, model_b) = b;
            let conn_a = &all_connections[*ci_a];
            let conn_b = &all_connections[*ci_b];
            
            conn_a.provider.cmp(&conn_b.provider)
                .then_with(|| model_a.cmp(model_b))
                .then_with(|| ci_a.cmp(ci_b))
        });
        
        // 在确定性排序基础上，用 bandit 评分微调（仅当评分差异显著时）
        let bandit_keys: Vec<(String, String, Option<String>)> = candidates
            .iter()
            .map(|(ci, model)| {
                let c = &all_connections[*ci];
                (c.provider.clone(), model.clone(), Some(c.id.clone()))
            })
            .collect();
        let ranked_order: Vec<usize> = state.bandit_router().rank_candidates(&bandit_keys);
        // 构建 index -> bandit_rank 的映射
        let mut bandit_rank_map = vec![0usize; candidates.len()];
        for (rank, &idx) in ranked_order.iter().enumerate() {
            bandit_rank_map[idx] = rank;
        }
        
        // 将 bandit 排名映射回原始索引
        let mut ranked_indices: Vec<usize> = (0..candidates.len()).collect();
        ranked_indices.sort_by(|&a, &b| {
            // 主排序：确定性顺序（已在 candidates 中排好）
            // 次排序：bandit 排名（仅当 provider+model 相同时生效）
            let (ci_a, model_a) = &candidates[a];
            let (ci_b, model_b) = &candidates[b];
            let conn_a = &all_connections[*ci_a];
            let conn_b = &all_connections[*ci_b];
            
            if conn_a.provider == conn_b.provider && model_a == model_b {
                // provider+model 相同，用 bandit 排名作为 tiebreaker
                bandit_rank_map[a].cmp(&bandit_rank_map[b])
            } else {
                // provider 或 model 不同，保持确定性顺序
                a.cmp(&b)
            }
        });
        if request.agent.is_some() {
            let me = request.agent.as_deref();
            ranked_indices.sort_by_key(|&idx| {
                let (ci, model) = &candidates[idx];
                let c = &all_connections[*ci];
                let key = format!("{}:{}:{}", c.provider, c.id, model);
                usize::from(state.occupancy().busy_by_others(&key, me))
            });
        }

        log::warn!(
            "紧急故障转移：{}/{} 失败，预算 {}s，共 {} 个候选",
            failed_def.id, failed_model, FAILOVER_BUDGET_SECS, ranked_indices.len()
        );

        let mut tried = 0usize;
        for &idx in &ranked_indices {
            let (ci, model) = &candidates[idx];
            let connection = &all_connections[*ci];
            // 预算检查：剩余时间不足一次尝试时放弃
            if Instant::now() + std::time::Duration::from_secs(MIN_ATTEMPT_SECS) >= deadline {
                log::warn!("紧急故障转移：预算即将耗尽（已尝试 {} 个候选），放弃", tried);
                break;
            }
            let Some(provider_def) = state.provider_registry().get(&connection.provider) else {
                continue;
            };
            let breaker_name = format!("{}:{}", provider_def.id, connection.id);
            if !state.resilience_manager().is_available(&breaker_name) {
                continue;
            }
            let model_breaker = format!("{}:{}:{}", provider_def.id, connection.id, model);
            if !state.resilience_manager().is_available(&model_breaker) {
                continue;
            }

            tried += 1;
            log::debug!(
                "紧急故障转移：尝试 {}/{}/{}",
                provider_def.id, model, connection.name
            );
            let result = self
                .handle_single_with_retry(
                    state, client, conn, request, provider_def, connection, model.as_str(), start,
                    Some(deadline), true, false,
                )
                .await;
            match result {
                Ok(output) => {
                    let latency_ms = start.elapsed().as_millis() as f64;
                    state.bandit_router().record_success(
                        &connection.provider, model.as_str(), Some(&connection.id), latency_ms,
                    );
                    if let Some(sid) = session_id {
                        state.sticky_session().set(sid, &provider_def.id, model, Some(&connection.id));
                    }
                    log::debug!(
                        "紧急故障转移：成功切换到 {}/{}/{}",
                        provider_def.id, model, connection.name
                    );
                    return Ok(output);
                }
                Err(e) => {
                    state.bandit_router().record_failure(
                        &connection.provider, model.as_str(), Some(&connection.id),
                    );
                    log::warn!("紧急故障转移：{}/{} 失败: {}", provider_def.id, model, e);
                }
            }
        }

        Err(AppError::Routing(format!(
            "紧急故障转移失败（已尝试 {} 个候选）",
            tried
        )))
    }

    /// 带重试与熔断的单连接请求处理
    ///
    /// 每次尝试前检查熔断器状态，执行后根据结果记录成功/失败。
    /// 对 5xx 和 429 错误按重试策略进行指数退避重试。
    ///
    /// # 参数
    /// - `state`：应用全局状态
    /// - `conn`：数据库连接
    /// - `request`：代理请求
    /// - `def`：提供商定义
    /// - `connection`：提供商连接
    /// - `model`：实际模型名
    /// - `start`：请求起始时间
    /// - `trip_breakers`：失败时是否记录熔断（连接级/模型级）。auto 路由仅有
    ///   单个候选时传 `false`——没有可切换的备选，进入冷静期只会把唯一的
    ///   模型挡住，不如每次请求都正常重试；多候选时传 `true` 维持原行为
    /// - `retry_all_errors`：单模型系统使用——全系统仅此一个可用模型、没有
    ///   备选可切换时，除 400（请求参数错误，重试必然同样失败）外的上游
    ///   错误一律按重试策略重试（常规模式仅重试 5xx/429/网络错误），
    ///   3 次尝试都失败才把错误交还调用方，不把一次失败直接透传终端；
    ///   同时跳过已打开的连接级/模型级熔断器拦截——没有备选时熔断只会
    ///   把唯一的模型挡成整体拒绝服务（粘性会话/别名等路径仍会触发熔断，
    ///   此处不豁免则单模型重试会被 CircuitOpen 快速失败架空）
    ///
    /// # 返回
    /// 成功时返回 `ProxyOutput`，失败时返回 `AppError`
    // 各参数承担独立职责（状态/客户端/连接/请求/路由目标），拆分结构体收益有限。
    #[allow(clippy::too_many_arguments)]
    async fn handle_single_with_retry(
        &self,
        state: &dyn EngineContext,
        client: &awc::Client,
        conn: &rusqlite::Connection,
        request: &ProxyRequest,
        def: &crate::providers::types::ProviderDef,
        connection: &vortex_store::db::models::ProviderConnection,
        model: &str,
        start: Instant,
        deadline: Option<Instant>,
        trip_breakers: bool,
        retry_all_errors: bool,
    ) -> Result<ProxyOutput> {
        // 记录智能体对该模型的占用（auto 路由据此做跨智能体软避让）
        if let Some(ref agent) = request.agent {
            let model_key = format!("{}:{}:{}", def.id, connection.id, model);
            state.occupancy().touch(&model_key, agent);
        }
        // 按提供商格式创建执行器（web 格式从上下文取桥接）
        let executor = self.executor_factory.create(def, state);
        let mut last_err = None;

        // 连接级熔断器：provider_id:connection_id（阈值 5，冷却 60s）
        let breaker_name = format!("{}:{}", def.id, connection.id);
        // 模型级熔断器：provider_id:connection_id:model（阈值 3，冷却 60s）。
        // 模型下线 / 无权限 / 不存在等"该模型不可用"的故障比连接级故障
        // 更早触发快速失败，别名故障转移可更快跳到下一个目标。
        let model_breaker = format!("{}:{}:{}", def.id, connection.id, model);

        // 重试次数：web（浏览器会话）有副作用——失败重试会往网页会话里
        // 重复提问，且失败多为登录态/风控问题，重试无意义，只尝试一次
        let max_attempts = if def.api_format == "web" {
            0
        } else {
            self.retry_policy.max_retries()
        };

        // 重试循环
        for attempt in 0..=max_attempts {
            // 故障转移时间预算耗尽：停止重试（紧急故障转移场景传入 deadline）
            if let Some(d) = deadline
                && Instant::now() >= d
            {
                if last_err.is_none() {
                    last_err = Some(AppError::Routing("failover deadline exceeded".into()));
                }
                break;
            }
            // 连接级熔断器打开时跳过执行（快速失败）
            // 单模型模式（retry_all_errors）例外：没有备选可切换，熔断只会
            // 把唯一的模型挡成整体拒绝服务，放行真实请求保持正常重试
            if !retry_all_errors
                && !state.resilience_manager().is_available(&breaker_name)
            {
                last_err = Some(AppError::CircuitOpen(breaker_name.clone()));
                break;
            }
            // 模型级熔断器打开时同样快速失败（单模型例外同上）
            if !retry_all_errors
                && !state.resilience_manager().is_available(&model_breaker)
            {
                log::warn!(
                    "模型级熔断器打开，快速失败：{} (冷却后自动探测)",
                    model_breaker
                );
                last_err = Some(AppError::CircuitOpen(model_breaker.clone()));
                break;
            }

            // 速率限制检查：RPM/RPD/TPM/TPD
            let estimated_tokens = estimate_request_tokens(&request.messages);
            if !state.rate_limiter().check(&def.id, model, Some(&connection.id), estimated_tokens) {
                log::warn!(
                    "速率限制触发，跳过：{}/{} (连接: {})",
                    def.id, model, connection.id
                );
                last_err = Some(AppError::CircuitOpen(format!("rate-limited:{}:{}", def.id, model)));
                break;
            }

            // 构造流式用量落库回调（流结束时由 sse.rs 调用）
            let cb_pool = state.db_pool().clone();
            let cb_provider = connection.name.clone();
            let cb_model = model.to_string();
            let cb_conn = connection.id.clone();
            let cb_api_key = request.api_key.clone();
            let cb_start = start;
            let cb_provider_id = def.id.clone();
            let cb_rate_limiter = state.rate_limiter().clone();
            // 请求体输入 token 估算值：上游未返回 usage 时回填输入侧
            let cb_req_input = estimate_request_tokens(&request.messages);
            let cb_saved_tokens = request.saved_tokens;
            let cb_agent = request.agent.clone();
            let usage_cb: UsageCallback = Arc::new(move |usage: StreamUsage, ok: bool| {
                let Ok(c) = db_core::get_conn(&cb_pool) else { return };
                let latency = cb_start.elapsed().as_millis() as i64;
                // 估算兜底：上游未返回输入 token 时用请求体估算值补齐
                let (input_tokens, usage_estimated) = if usage.estimated && usage.input_tokens == 0 {
                    (cb_req_input, true)
                } else {
                    (usage.input_tokens, usage.estimated)
                };
                let entry = UsageEntry {
                    id: 0,
                    provider: Some(cb_provider.clone()),
                    model: Some(cb_model.clone()),
                    connection_id: Some(cb_conn.clone()),
                    api_key_id: cb_api_key.clone(),
                    api_key_name: None,
                    tokens_input: input_tokens,
                    tokens_output: usage.output_tokens,
                    tokens_cache_read: usage.cache_read,
                    tokens_cache_creation: usage.cache_creation,
                    tokens_reasoning: usage.reasoning,
                    service_tier: "standard".to_string(),
                    status: if ok { "success".to_string() } else { "error".to_string() },
                    success: ok,
                    error_code: if ok { None } else { Some("stream_error".to_string()) },
                    latency_ms: Some(latency),
                    ttft_ms: None,
                    cost: 0.0,
                    usage_estimated,
                    saved_tokens: cb_saved_tokens,
                    agent: cb_agent.clone(),
                    timestamp: chrono::Utc::now().to_rfc3339(),
                };
                let _ = db_usage::record(&c, &entry);
                // 记数速率限制用量
                let total_tokens = input_tokens + usage.output_tokens;
                cb_rate_limiter.record(&cb_provider_id, &cb_model, Some(&cb_conn), total_tokens);
                let _ = db_rate_limits::record_usage(&c, &cb_provider_id, &cb_model, Some(&cb_conn), total_tokens);
            });

            // 时间预算封顶：传入 deadline（auto 路由 15s / 紧急故障转移 10s）时，
            // 单次上游执行以剩余预算为超时上限，防止首字节 60s 超时拖垮整体预算；
            // deadline 为 None（常规路由）时行为不变
            let execute_fut = executor.execute(client, request, def, connection, model, Some(usage_cb));
            let exec_result = match deadline {
                Some(d) => {
                    let remaining = d.saturating_duration_since(Instant::now());
                    if remaining.is_zero() {
                        last_err = Some(AppError::Routing("time budget exhausted".into()));
                        break;
                    }
                    match tokio::time::timeout(remaining, execute_fut).await {
                        Ok(result) => result,
                        Err(_) => {
                            log::warn!(
                                "时间预算耗尽：{}/{}（连接 {}）本次尝试被截断（上限 {:.1}s）",
                                def.id,
                                model,
                                connection.id,
                                remaining.as_secs_f32()
                            );
                            last_err = Some(AppError::Provider(format!(
                                "上游响应超出剩余时间预算（{:.1}s）",
                                remaining.as_secs_f32()
                            )));
                            break;
                        }
                    }
                }
                None => execute_fut.await,
            };

            match exec_result {
                Ok(ExecutorOutput::Json(body)) => {
                    // 非流式成功：提取用量、记录成功、写入用量条目
                    let extracted = extract_usage_from_response(&body, def.api_format.as_str());
                    // 估算兜底：上游未返回输入 token 时用请求体估算值补齐
                    let tokens_in = if extracted.estimated && extracted.input_tokens == 0 {
                        estimate_request_tokens(&request.messages)
                    } else {
                        extracted.input_tokens
                    };
                    let latency = start.elapsed().as_millis() as i64;
                    let _ = db_providers::reset_backoff(conn, &connection.id);
                    let _ = db_providers::increment_usage(conn, &connection.id);
                    state.resilience_manager().record_success(&breaker_name);
                    state.resilience_manager().record_success(&model_breaker);
                    let entry = UsageEntry {
                        id: 0,
                        provider: Some(def.id.clone()),
                        model: Some(model.to_string()),
                        connection_id: Some(connection.id.clone()),
                        api_key_id: request.api_key.clone(),
                        api_key_name: None,
                        tokens_input: tokens_in,
                        tokens_output: extracted.output_tokens,
                        tokens_cache_read: extracted.cache_read,
                        tokens_cache_creation: extracted.cache_creation,
                        tokens_reasoning: extracted.reasoning,
                        service_tier: "standard".to_string(),
                        status: "success".to_string(),
                        success: true,
                        error_code: None,
                        latency_ms: Some(latency),
                        ttft_ms: None,
                        cost: extracted.cost,
                        usage_estimated: extracted.estimated,
                        saved_tokens: request.saved_tokens,
                        agent: request.agent.clone(),
                        timestamp: chrono::Utc::now().to_rfc3339(),
                    };
                    let _ = db_usage::record(conn, &entry);

                    // 记数速率限制用量
                    let total_tokens = tokens_in + extracted.output_tokens;
                    state.rate_limiter().record(&def.id, model, Some(&connection.id), total_tokens);
                    let _ = db_rate_limits::record_usage(conn, &def.id, model, Some(&connection.id), total_tokens);

                    // 记数 bandit 评分
                    state.bandit_router().record_success(&def.id, model, Some(&connection.id), latency as f64);

                    // Tool-call rescue：检测并救援纯文本 tool call
                    let mut body = body;
                    let rescued = tool_call_rescue::rescue_from_response(&mut body);
                    if rescued {
                        log::info!("Tool-call rescue: 纯文本 tool call 已转换为结构化格式");
                    }

                    return Ok(ProxyOutput::Response(body));
                }
                Ok(ExecutorOutput::Stream(stream)) => {
                    // 流式响应直接透传，token 用量由回调在流结束时写库
                    let _ = db_providers::reset_backoff(conn, &connection.id);
                    let _ = db_providers::increment_usage(conn, &connection.id);
                    state.resilience_manager().record_success(&breaker_name);
                    state.resilience_manager().record_success(&model_breaker);

                    return Ok(ProxyOutput::Stream(stream));
                }
                Ok(ExecutorOutput::UpstreamError { status, body }) => {
                    // 上游返回非 2xx
                    let status_code = status;
                    log::warn!(
                        "上游返回 HTTP {} (attempt {}/{}): {}",
                        status_code,
                        attempt + 1,
                        max_attempts + 1,
                        body.chars().take(500).collect::<String>()
                    );
                    // 单模型模式（retry_all_errors）：没有备选模型可切换，
                    // 除 400（请求参数错误，重试必然同样失败）外一律重试，
                    // 3 次尝试都失败才把错误交给紧急故障转移/终端
                    let retryable = if retry_all_errors {
                        status_code != 400
                    } else {
                        self.retry_policy.should_retry(attempt, Some(status_code))
                    };
                    if attempt >= max_attempts || !retryable {
                        // 不可重试：429 时增加退避时间，记录熔断失败
                        if status_code == 429 {
                            let retry_after = chrono::Utc::now() + chrono::Duration::seconds(60);
                            let _ = db_providers::increment_backoff(conn, &connection.id, Some(retry_after.to_rfc3339().as_str()));
                        }
                        // trip_breakers=false（auto 单候选）时跳过：唯一模型进冷静期
                        // 只会挡住自己，没有备选可切换，保持每次请求正常重试
                        if trip_breakers {
                            state.resilience_manager().record_failure(&breaker_name);
                            // 模型级熔断：4xx（除 429）通常意味着"该模型不可用"
                            //（下线 / 无权限 / 不存在），比连接级更快触发快速失败
                            state.resilience_manager().record_failure_cfg(&model_breaker, 3, 60);
                        }
                        // bandit 评分记录失败
                        state.bandit_router().record_failure(&def.id, model, Some(&connection.id));
                        // 原样透传上游状态码与响应体，方便下游排查
                        return Err(AppError::Upstream { status: status_code, body });
                    }

                    // 可重试：指数退避等待后继续（剩余预算不足"等待+重试"时不再等待）
                    let delay = self.retry_policy.delay_for_attempt(attempt);
                    if let Some(d) = deadline
                        && Instant::now() + delay >= d
                    {
                        log::warn!("剩余时间预算不足退避重试：{}/{}，停止重试", def.id, model);
                        break;
                    }
                    tokio::time::sleep(delay).await;
                    last_err = Some(AppError::Upstream { status: status_code, body });
                }
                Err(e) => {
                    // 网络错误或其他异常
                    let err_chain = format!("{}", e);
                    log::warn!(
                        "上游请求失败 (attempt {}/{}): {} — provider: {}, connection: {}, model: {}",
                        attempt + 1,
                        max_attempts + 1,
                        err_chain,
                        def.id,
                        connection.id,
                        model
                    );
                    // trip_breakers=false（auto 单候选）时跳过连接级/模型级熔断记录
                    if trip_breakers {
                        state.resilience_manager().record_failure(&breaker_name);
                        state.resilience_manager().record_failure_cfg(&model_breaker, 3, 60);
                    }
                    // bandit 评分记录失败
                    state.bandit_router().record_failure(&def.id, model, Some(&connection.id));
                    if attempt >= max_attempts || !self.retry_policy.should_retry(attempt, None) {
                        return Err(e);
                    }
                    // 剩余预算不足"等待+重试"时不再等待，保证不超出整体时间预算
                    let delay = self.retry_policy.delay_for_attempt(attempt);
                    if let Some(d) = deadline
                        && Instant::now() + delay >= d
                    {
                        log::warn!("剩余时间预算不足退避重试：{}/{}，停止重试", def.id, model);
                        break;
                    }
                    // 指数退避等待后继续
                    tokio::time::sleep(delay).await;
                    last_err = Some(e);
                }
            }
        }

        Err(last_err.unwrap_or_else(|| AppError::Provider("All retries exhausted".into())))
    }
}

/// 从响应体中提取用量信息（输入/输出 token 数与费用）
///
/// 根据不同的 API 格式从响应 JSON 中提取对应的用量字段：
/// - `anthropic`：`usage.input_tokens` / `usage.output_tokens`
/// - `gemini`：`usageMetadata.promptTokenCount` / `usageMetadata.candidatesTokenCount`
/// - 其他（OpenAI）：`usage.prompt_tokens` / `usage.completion_tokens`
///
/// 上游未返回用量时，按响应中的文本内容估算输出 token 并标记 `estimated=true`，
/// 输入 token 由调用方按请求体估算回填。
///
/// # 参数
/// - `body`：响应 JSON 体
/// - `api_format`：API 格式标识
///
/// # 返回
/// `UsageExtract` 结构体，包含输入/输出/缓存/推理 token 数、费用与是否估算标志
fn extract_usage_from_response(body: &serde_json::Value, api_format: &str) -> UsageExtract {
    let usage = body.get("usage");
    let (tokens_in, tokens_out, cache_creation, cache_read, reasoning) = match api_format {
        "anthropic" => {
            let input = usage
                .and_then(|u| u.get("input_tokens"))
                .or_else(|| usage.and_then(|u| u.get("prompt_tokens")))
                .and_then(|v| v.as_i64())
                .unwrap_or(0);
            let output = usage
                .and_then(|u| u.get("output_tokens"))
                .or_else(|| usage.and_then(|u| u.get("completion_tokens")))
                .and_then(|v| v.as_i64())
                .unwrap_or(0);
            let cc = usage
                .and_then(|u| u.get("cache_creation_input_tokens"))
                .and_then(|v| v.as_i64())
                .unwrap_or(0);
            let cr = usage
                .and_then(|u| u.get("cache_read_input_tokens"))
                .and_then(|v| v.as_i64())
                .unwrap_or(0);
            (input, output, cc, cr, 0)
        }
        "gemini" => {
            let meta = body.get("usageMetadata");
            let input = meta
                .and_then(|u| u.get("promptTokenCount"))
                .or_else(|| usage.and_then(|u| u.get("prompt_tokens")))
                .and_then(|v| v.as_i64())
                .unwrap_or(0);
            let output = meta
                .and_then(|u| u.get("candidatesTokenCount"))
                .or_else(|| usage.and_then(|u| u.get("completion_tokens")))
                .and_then(|v| v.as_i64())
                .unwrap_or(0);
            (input, output, 0, 0, 0)
        }
        _ => {
            let input = usage
                .and_then(|u| u.get("prompt_tokens"))
                .and_then(|v| v.as_i64())
                .unwrap_or(0);
            let output = usage
                .and_then(|u| u.get("completion_tokens"))
                .and_then(|v| v.as_i64())
                .unwrap_or(0);
            let reasoning = usage
                .and_then(|u| u.get("completion_tokens_details"))
                .and_then(|d| d.get("reasoning_tokens"))
                .and_then(|v| v.as_i64())
                .unwrap_or(0);
            (input, output, 0, 0, reasoning)
        }
    };

    // 上游返回了真实用量
    if tokens_in > 0 || tokens_out > 0 {
        return UsageExtract {
            input_tokens: tokens_in,
            output_tokens: tokens_out,
            cache_creation,
            cache_read,
            reasoning,
            cost: 0.0,
            estimated: false,
        };
    }

    // 上游未返回用量：按响应文本内容估算输出 token（输入由调用方按请求体回填）
    let text = body
        .get("choices")
        .and_then(|c| c.get(0))
        .and_then(|c| c.get("message"))
        .and_then(|m| m.get("content"))
        .and_then(|c| c.as_str())
        .unwrap_or("");
    if !text.is_empty() {
        return UsageExtract {
            input_tokens: 0,
            output_tokens: sse::estimate_tokens_from_text(text),
            estimated: true,
            ..Default::default()
        };
    }

    // 费用暂未实现，固定返回 0.0
    UsageExtract {
        input_tokens: tokens_in,
        output_tokens: tokens_out,
        cache_creation,
        cache_read,
        reasoning,
        cost: 0.0,
        estimated: false,
    }
}

/// 按请求体估算输入 token 数。
///
/// 遍历 `messages` 数组中所有消息的文本内容（string content 或
/// content 数组中的 text 部分）与顶层 `system` 字段，按字符数粗略估算。
/// 仅在上游未返回真实用量时作为兜底使用。
///
/// # 参数
/// - `body`：OpenAI 格式请求体
///
/// # 返回
/// 估算的输入 token 数
fn estimate_request_tokens(body: &serde_json::Value) -> i64 {
    let mut text = String::new();
    // system 提示词（string 或 content 数组）
    if let Some(sys) = body.get("system") {
        collect_text(sys, &mut text);
    }
    if let Some(messages) = body.get("messages").and_then(|m| m.as_array()) {
        for msg in messages {
            if let Some(content) = msg.get("content") {
                collect_text(content, &mut text);
            }
        }
    }
    if text.is_empty() {
        return 0;
    }
    sse::estimate_tokens_from_text(&text)
}

/// 递归收集 JSON 值中的文本内容到缓冲区。
///
/// 支持 string（直接追加）与数组（遍历其中的 text / thinking 字段）两种形态，
/// 对应 OpenAI 请求体中 content 的 string 与分段两种写法。
fn collect_text(v: &serde_json::Value, out: &mut String) {
    match v {
        serde_json::Value::String(s) => out.push_str(s),
        serde_json::Value::Array(arr) => {
            for item in arr {
                for key in ["text", "thinking"] {
                    if let Some(t) = item.get(key).and_then(|t| t.as_str()) {
                        out.push_str(t);
                    }
                }
            }
        }
        _ => {}
    }
}

use vortex_store::db::api_keys as db_api_keys;

#[cfg(test)]
mod auto_exclusion_tests {
    use super::ProxyEngine;
    use vortex_store::db::models::{ModelAlias, ModelAliasTarget};

    fn alias(id: &str, is_active: bool, targets: Vec<(&str, &str)>) -> ModelAlias {
        ModelAlias {
            id: id.into(),
            alias: id.into(),
            targets: targets
                .into_iter()
                .map(|(p, m)| ModelAliasTarget { provider: p.into(), model: m.into(), connection_id: None })
                .collect(),
            is_active,
            source: "manual".into(),
            created_at: String::new(),
            updated_at: String::new(),
            sort_order: 0,
        }
    }

    #[test]
    fn inactive_alias_targets_are_excluded() {
        let aliases = vec![alias("a1", false, vec![("openai", "gpt-x")])];
        let excluded = ProxyEngine::auto_excluded_pairs(&aliases);
        assert!(excluded.contains(&("openai".into(), "gpt-x".into())));
        assert_eq!(excluded.len(), 1);
    }

    #[test]
    fn active_alias_targets_are_never_excluded() {
        let aliases = vec![alias("a1", true, vec![("openai", "gpt-x")])];
        assert!(ProxyEngine::auto_excluded_pairs(&aliases).is_empty());
    }

    #[test]
    fn active_reference_keeps_target_usable() {
        // 同一 (provider, model) 被停用映射与启用映射同时引用：保持可用
        let aliases = vec![
            alias("off", false, vec![("openai", "gpt-x")]),
            alias("on", true, vec![("openai", "gpt-x")]),
        ];
        assert!(ProxyEngine::auto_excluded_pairs(&aliases).is_empty());
    }

    #[test]
    fn only_all_inactive_references_are_excluded() {
        // 模型 A 仅被停用映射引用 → 排除；模型 B 另有启用引用 → 保留；
        // 模型 C 无任何映射引用 → 不受映射语义影响
        let aliases = vec![
            alias("off", false, vec![("openai", "model-a"), ("openai", "model-b")]),
            alias("on", true, vec![("openai", "model-b")]),
        ];
        let excluded = ProxyEngine::auto_excluded_pairs(&aliases);
        assert!(excluded.contains(&("openai".into(), "model-a".into())));
        assert!(!excluded.contains(&("openai".into(), "model-b".into())));
        assert!(!excluded.contains(&("openai".into(), "model-c".into())));
    }

    #[test]
    fn empty_aliases_exclude_nothing() {
        assert!(ProxyEngine::auto_excluded_pairs(&[]).is_empty());
    }
}

#[cfg(test)]
mod resolve_route_tests {
    use super::ProxyEngine;
    use crate::providers::ProviderRegistry;
    use crate::routing::resilience::ResilienceManager;
    use vortex_store::db::models::{CreateProviderRequest, ProviderModel, ProxyRequest};
    use vortex_store::db::providers as db_providers;

    fn setup_db() -> rusqlite::Connection {
        let conn = rusqlite::Connection::open_in_memory().unwrap();
        vortex_store::db::migration::run_migrations(&conn).unwrap();
        conn
    }

    fn create_conn(
        conn: &rusqlite::Connection,
        name: &str,
        priority: i32,
        default_model: Option<&str>,
        models: Vec<&str>,
    ) -> String {
        let created = db_providers::create(
            conn,
            &CreateProviderRequest {
                provider: "custom-openai".into(),
                auth_type: Some("apikey".into()),
                name: name.into(),
                email: None,
                api_key: None,
                access_token: None,
                refresh_token: None,
                project_id: None,
                base_url: Some("https://example.com/v1".into()),
                priority: Some(priority),
                group_name: None,
                max_concurrent: None,
                default_model: default_model.map(|s| s.into()),
                models: if models.is_empty() {
                    None
                } else {
                    Some(models.into_iter().map(|id| ProviderModel { id: id.into(), name: None }).collect())
                },
                display_name: Some(name.into()),
                api_protocol: Some("openai".into()),
                chat_path: None,
                custom_provider_id: None,
                provider_specific_data: None,
            },
            b"",
        )
        .unwrap();
        created.id
    }

    fn request_for(model: &str) -> ProxyRequest {
        ProxyRequest {
            model: model.into(),
            messages: serde_json::json!([{"role": "user", "content": "hi"}]),
            stream: false,
            temperature: None,
            max_tokens: None,
            top_p: None,
            api_key: None,
            agent: None,
            source_format: "openai".into(),
            extra: serde_json::json!({}),
            saved_tokens: 0,
        }
    }

    fn resolve(
        conn: &rusqlite::Connection,
        registry: &ProviderRegistry,
        resilience: &ResilienceManager,
        model: &str,
    ) -> (String, Option<String>, String) {
        let (def, connection, model) = ProxyEngine::new()
            .resolve_route(conn, registry, &request_for(model), b"", resilience)
            .unwrap();
        (def.id, connection.map(|c| c.name), model)
    }

    /// 裸模型名命中某连接挂载的模型时，必须路由到该连接，
    /// 而不是坠入 default_model 兜底被路由到更高优先级连接的默认模型。
    #[test]
    fn bare_model_name_routes_to_mounting_connection() {
        let conn = setup_db();
        // 高优先级连接（仅有默认模型，未挂载 xing4.1-preview）
        create_conn(&conn, "Atria-asi", 10, Some("Atria-Dawn-Preview"), vec![]);
        // 低优先级连接，显式挂载 xing4.1-preview
        create_conn(&conn, "天翼AI", 0, Some("xing4.1-preview"), vec!["xing4.1-preview"]);

        let registry = ProviderRegistry::new();
        let resilience = ResilienceManager::new();

        let (provider, connection, model) = resolve(&conn, &registry, &resilience, "xing4.1-preview");
        assert_eq!(provider, "custom-openai");
        assert_eq!(connection.as_deref(), Some("天翼AI"));
        assert_eq!(model, "xing4.1-preview");
    }

    /// 大小写不敏感：请求 XING4.1-PREVIEW 仍命中挂载的 xing4.1-preview，
    /// 且发往上游的模型名使用挂载配置的原始大小写。
    #[test]
    fn bare_model_match_is_case_insensitive_and_uses_mounted_id() {
        let conn = setup_db();
        create_conn(&conn, "Atria-asi", 10, Some("Atria-Dawn-Preview"), vec![]);
        create_conn(&conn, "天翼AI", 0, Some("xing4.1-preview"), vec!["xing4.1-preview"]);

        let registry = ProviderRegistry::new();
        let resilience = ResilienceManager::new();

        let (_, connection, model) = resolve(&conn, &registry, &resilience, "XING4.1-PREVIEW");
        assert_eq!(connection.as_deref(), Some("天翼AI"));
        assert_eq!(model, "xing4.1-preview");
    }

    /// 无法解析的原生模型名（如 Claude Code 的 claude-sonnet-4）
    /// 仍回退到 default_model 兜底，保持既有行为。
    #[test]
    fn unresolvable_native_name_still_falls_back_to_default_model() {
        let conn = setup_db();
        create_conn(&conn, "Atria-asi", 10, Some("Atria-Dawn-Preview"), vec![]);

        let registry = ProviderRegistry::new();
        let resilience = ResilienceManager::new();

        let (provider, connection, model) = resolve(&conn, &registry, &resilience, "claude-sonnet-4");
        assert_eq!(provider, "custom-openai");
        assert_eq!(connection.as_deref(), Some("Atria-asi"));
        assert_eq!(model, "Atria-Dawn-Preview");
    }

    /// 连接仅配置 default_model 未挂载模型列表时，
    /// 裸模型名与 default_model 相等也应命中该连接。
    #[test]
    fn bare_model_matching_default_model_only_connection() {
        let conn = setup_db();
        create_conn(&conn, "Atria-asi", 10, Some("Atria-Dawn-Preview"), vec![]);
        create_conn(&conn, "天翼AI", 0, Some("xing4.1-preview"), vec![]);

        let registry = ProviderRegistry::new();
        let resilience = ResilienceManager::new();

        let (_, connection, model) = resolve(&conn, &registry, &resilience, "xing4.1-preview");
        assert_eq!(connection.as_deref(), Some("天翼AI"));
        assert_eq!(model, "xing4.1-preview");
    }

    /// 测试失败的连接不参与裸模型名匹配：
    /// 请求仍命中健康的挂载连接，而非测试失败的高优先级连接。
    #[test]
    fn test_failed_connection_is_skipped_in_bare_model_match() {
        let conn = setup_db();
        let failed_id = create_conn(&conn, "故障连接", 20, Some("xing4.1-preview"), vec!["xing4.1-preview"]);
        create_conn(&conn, "健康连接", 10, Some("xing4.1-preview"), vec!["xing4.1-preview"]);
        db_providers::update_test_status(&conn, &failed_id, "error", Some("connection refused"), None).unwrap();

        let registry = ProviderRegistry::new();
        let resilience = ResilienceManager::new();

        let (_, connection, model) = resolve(&conn, &registry, &resilience, "xing4.1-preview");
        assert_eq!(connection.as_deref(), Some("健康连接"));
        assert_eq!(model, "xing4.1-preview");
    }

    /// 测试失败的连接不参与 default_model 兜底：
    /// 原生模型名回退时跳过测试失败的高优先级连接，落到健康的默认模型连接。
    #[test]
    fn test_failed_connection_is_skipped_in_default_model_fallback() {
        let conn = setup_db();
        let failed_id = create_conn(&conn, "Atria-asi", 10, Some("Atria-Dawn-Preview"), vec![]);
        create_conn(&conn, "天翼AI", 0, Some("xing4.1-preview"), vec![]);
        db_providers::update_test_status(&conn, &failed_id, "failed", Some("timeout"), None).unwrap();

        let registry = ProviderRegistry::new();
        let resilience = ResilienceManager::new();

        let (_, connection, model) = resolve(&conn, &registry, &resilience, "claude-sonnet-4");
        assert_eq!(connection.as_deref(), Some("天翼AI"));
        assert_eq!(model, "xing4.1-preview");
    }

    /// 全部连接测试失败时无法解析路由，返回错误而非继续使用故障连接。
    #[test]
    fn all_connections_test_failed_yields_routing_error() {
        let conn = setup_db();
        let failed_id = create_conn(&conn, "Atria-asi", 10, Some("Atria-Dawn-Preview"), vec![]);
        db_providers::update_test_status(&conn, &failed_id, "invalid", Some("bad key"), None).unwrap();

        let registry = ProviderRegistry::new();
        let resilience = ResilienceManager::new();

        let result = ProxyEngine::new()
            .resolve_route(&conn, &registry, &request_for("claude-sonnet-4"), b"", &resilience);
        assert!(result.is_err());
    }

    /// 单模型检测：全系统仅一个可用模型且与请求模型一致时返回 true。
    #[test]
    fn single_model_system_detected() {
        let conn = setup_db();
        create_conn(&conn, "唯一连接", 10, Some("xing4.1-preview"), vec!["xing4.1-preview"]);
        let registry = ProviderRegistry::new();

        assert!(ProxyEngine::is_single_model_system(&registry, &conn, b"", "xing4.1-preview"));
        // 请求模型与唯一可用模型不一致：保持常规行为
        assert!(!ProxyEngine::is_single_model_system(&registry, &conn, b"", "other-model"));
    }

    /// 多个可用模型（无论是否同连接）不视为单模型系统。
    #[test]
    fn multiple_models_are_not_single_model_system() {
        let conn = setup_db();
        create_conn(&conn, "A", 10, None, vec!["m1", "m2"]);
        create_conn(&conn, "B", 5, None, vec!["m3"]);
        let registry = ProviderRegistry::new();

        assert!(!ProxyEngine::is_single_model_system(&registry, &conn, b"", "m1"));
    }

    /// 同名模型挂多个连接（多把 key）仍算一个模型。
    #[test]
    fn same_model_on_multiple_connections_counts_once() {
        let conn = setup_db();
        create_conn(&conn, "A", 10, None, vec!["m1"]);
        create_conn(&conn, "B", 5, None, vec!["m1"]);
        let registry = ProviderRegistry::new();

        assert!(ProxyEngine::is_single_model_system(&registry, &conn, b"", "m1"));
    }

    /// 仅配置 default_model 未挂载模型列表的连接同样计入可用模型。
    #[test]
    fn default_only_connection_counts_as_single_model() {
        let conn = setup_db();
        create_conn(&conn, "Atria-asi", 10, Some("Atria-Dawn-Preview"), vec![]);
        let registry = ProviderRegistry::new();

        assert!(ProxyEngine::is_single_model_system(&registry, &conn, b"", "Atria-Dawn-Preview"));
    }

    /// 测试失败连接的模型不可用，不计入可用模型数。
    #[test]
    fn test_failed_connection_excluded_from_single_model_detection() {
        let conn = setup_db();
        let failed_id = create_conn(&conn, "故障连接", 10, None, vec!["m1"]);
        create_conn(&conn, "健康连接", 5, None, vec!["m2"]);
        db_providers::update_test_status(&conn, &failed_id, "error", Some("connection refused"), None).unwrap();
        let registry = ProviderRegistry::new();

        // 排除故障连接的 m1 后仅剩 m2：单模型
        assert!(ProxyEngine::is_single_model_system(&registry, &conn, b"", "m2"));
        assert!(!ProxyEngine::is_single_model_system(&registry, &conn, b"", "m1"));
    }
}
