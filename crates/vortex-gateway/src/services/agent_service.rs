//! 智能体集成业务逻辑服务。
//!
//! 提供智能体检测、配置预览/应用/恢复、备份列表等操作，
//! 供 Tauri IPC 命令和 HTTP 端点复用。

use std::path::PathBuf;

use serde::{Deserialize, Serialize};

use vortex_store::db::{core as db_core, model_aliases as db_aliases, providers as db_providers, settings as db_settings};

use crate::agent_integrations::{
    AdapterRegistry, AgentKind, ConfigPreview, ConfigResult, DetectContext,
    DetectedAgent, ModelInfo, RestoreResult, VortexGatewayConfig,
};
use crate::agent_integrations::backup::BackupManager;
use crate::agent_integrations::detect;
use crate::AppState;

/// 智能体检测响应
#[derive(Debug, Serialize, Deserialize)]
pub struct DetectAgentsResponse {
    pub agents: Vec<DetectedAgent>,
    pub elapsed_ms: u64,
}

/// 配置预览响应
#[derive(Debug, Serialize, Deserialize)]
pub struct PreviewConfigResponse {
    pub preview: ConfigPreview,
    pub warnings: Vec<String>,
}

/// 应用配置请求
#[derive(Debug, Deserialize)]
pub struct ApplyConfigRequest {
    pub agent: AgentKind,
    pub confirmed: bool,
}

/// 应用配置响应
#[derive(Debug, Serialize, Deserialize)]
pub struct ApplyConfigResponse {
    pub result: ConfigResult,
}

/// 恢复配置请求
#[derive(Debug, Deserialize)]
pub struct RestoreConfigRequest {
    pub agent: AgentKind,
    pub backup_id: String,
}

/// 恢复配置响应
#[derive(Debug, Serialize, Deserialize)]
pub struct RestoreConfigResponse {
    pub result: RestoreResult,
}

/// 备份列表响应
#[derive(Debug, Serialize, Deserialize)]
pub struct ListBackupsResponse {
    pub backups: Vec<BackupInfo>,
}

/// 备份信息
#[derive(Debug, Serialize, Deserialize)]
pub struct BackupInfo {
    pub id: String,
    pub agent: AgentKind,
    pub created_at: String,
    pub file_count: usize,
}

/// 检测所有智能体。
pub fn detect_agents(state: &AppState) -> Result<DetectAgentsResponse, String> {
    let start = std::time::Instant::now();
    let home = detect::get_home_dir().ok_or_else(|| "无法获取用户主目录".to_string())?;
    let ctx = DetectContext::new(home, gateway_hosts(state));
    let registry = AdapterRegistry::new();
    let agents = registry.detect_all(&ctx);
    Ok(DetectAgentsResponse {
        agents,
        elapsed_ms: start.elapsed().as_millis() as u64,
    })
}

/// 构建网关自身接入地址列表（host:port），用于判断下游配置是否指向本网关。
///
/// 覆盖 HTTP 主端口与 HTTPS 端口的所有访问形式（127.0.0.1 / localhost /
/// 接入域名），使手动配置任意形式的 baseUrl 均可被识别为「已接入」。
fn gateway_hosts(state: &AppState) -> Vec<String> {
    let cfg = &state.config;
    let mut hosts = vec![
        format!("127.0.0.1:{}", cfg.port),
        format!("localhost:{}", cfg.port),
    ];
    if cfg.tls_enabled {
        hosts.push(format!("127.0.0.1:{}", cfg.tls_https_port));
        hosts.push(format!("localhost:{}", cfg.tls_https_port));
        if let Some(domain) = cfg.tls_domain.as_deref() {
            if !domain.is_empty() {
                hosts.push(format!("{}:{}", domain, cfg.tls_https_port));
            }
        }
    }
    hosts
}

/// 预览配置变更。
pub fn preview_config(state: &AppState, agent: AgentKind) -> Result<PreviewConfigResponse, String> {
    let home = detect::get_home_dir().ok_or_else(|| "无法获取用户主目录".to_string())?;
    let gateway_config = get_gateway_config(state)?;
    let registry = AdapterRegistry::new();
    let adapter = registry.get(agent).ok_or_else(|| format!("不支持的智能体类型: {:?}", agent))?;
    let preview = adapter.preview(&home, &gateway_config)?;
    Ok(PreviewConfigResponse { preview, warnings: Vec::new() })
}

/// 应用配置。
pub fn apply_config(state: &AppState, request: ApplyConfigRequest) -> Result<ApplyConfigResponse, String> {
    if !request.confirmed {
        return Err("请先确认配置变更".to_string());
    }
    let home = detect::get_home_dir().ok_or_else(|| "无法获取用户主目录".to_string())?;
    let gateway_config = get_gateway_config(state)?;
    let backup_dir = get_backup_dir()?;
    let registry = AdapterRegistry::new();
    let adapter = registry.get(request.agent).ok_or_else(|| format!("不支持的智能体类型: {:?}", request.agent))?;
    let result = adapter.apply(&home, &gateway_config, &backup_dir)?;
    Ok(ApplyConfigResponse { result })
}

/// 恢复配置。
pub fn restore_config(request: RestoreConfigRequest) -> Result<RestoreConfigResponse, String> {
    let home = detect::get_home_dir().ok_or_else(|| "无法获取用户主目录".to_string())?;
    let backup_dir = get_backup_dir()?;
    let registry = AdapterRegistry::new();
    let adapter = registry.get(request.agent).ok_or_else(|| format!("不支持的智能体类型: {:?}", request.agent))?;
    let result = adapter.restore(&home, &request.backup_id, &backup_dir)?;
    Ok(RestoreConfigResponse { result })
}

/// 列出备份。
pub fn list_backups() -> Result<ListBackupsResponse, String> {
    let backup_dir = get_backup_dir()?;
    let manager = BackupManager::new(backup_dir);
    let manifests = manager.list_backups()?;
    let backups = manifests.into_iter().map(|m| BackupInfo {
        id: m.id,
        agent: m.agent,
        created_at: m.created_at,
        file_count: m.files.len(),
    }).collect();
    Ok(ListBackupsResponse { backups })
}

/// 获取网关配置。
fn get_gateway_config(state: &AppState) -> Result<VortexGatewayConfig, String> {
    let port = state.proxy_port;
    // 自定义证书（公共 CA）+ 接入域名已配置且 HTTPS 已启用时，
    // 智能体接入地址改用域名 HTTPS（Node 系 CLI 信任公共根证书，零配置可用）
    let https_domain = if state.config.tls_enabled && state.config.tls_cert.is_some() {
        state.config.tls_domain.as_deref()
    } else {
        None
    };
    let conn = db_core::get_conn(&state.db_pool).map_err(|e| e.to_string())?;
    let settings = db_settings::get_settings(&conn).map_err(|e| e.to_string())?;
    let token = settings.get("access_token").and_then(|v| v.as_str()).map(|s| s.to_string()).unwrap_or_else(|| "default-token".to_string());
    let models = get_available_models(state)?;
    Ok(VortexGatewayConfig::new(port, token, models, https_domain, state.config.tls_https_port))
}

/// 获取可用模型列表（从数据库查询真实模型）。
fn get_available_models(state: &AppState) -> Result<Vec<ModelInfo>, String> {
    let conn = db_core::get_conn(&state.db_pool).map_err(|e| e.to_string())?;
    let mut models = Vec::new();
    let mut seen = std::collections::HashSet::new();

    let aliases = db_aliases::list(&conn).unwrap_or_default();
    let active_aliases: Vec<_> = aliases.iter().filter(|a| a.is_active).collect();

    let hide_mapped = db_settings::get(&conn, "settings", "general")
        .ok().flatten()
        .and_then(|v| v.get("hideMappedModels").cloned())
        .map(|v| v.as_bool().unwrap_or(true))
        .unwrap_or(true);

    let hide_all_real = hide_mapped && !active_aliases.is_empty();

    if !hide_all_real {
        for def in state.provider_registry.list() {
            let connections = db_providers::list_by_provider(&conn, &def.id, &state.encryption_key).unwrap_or_default();
            for c in connections.iter().filter(|c| c.is_active) {
                let ids: Vec<String> = match &c.models {
                    Some(list) if !list.is_empty() => list.iter().map(|m| m.id.clone()).collect(),
                    _ => c.default_model.clone().map(|m| vec![m]).unwrap_or_default(),
                };
                for id in ids {
                    if id.is_empty() { continue; }
                    let full = format!("{}/{}", def.id, id);
                    if !seen.insert(full.clone()) { continue; }
                    let display_name = c.models.as_ref()
                        .and_then(|ms| ms.iter().find(|m| m.id == id))
                        .and_then(|m| m.name.clone())
                        .unwrap_or_else(|| id.clone());
                    models.push(ModelInfo {
                        id: full,
                        name: display_name,
                        provider: def.id.clone(),
                        context_window: Some(200000),
                    });
                }
            }
        }
    }

    for alias in &active_aliases {
        if seen.insert(alias.alias.clone()) {
            models.push(ModelInfo {
                id: alias.alias.clone(),
                name: alias.alias.clone(),
                provider: "vortex".to_string(),
                context_window: Some(200000),
            });
        }
    }

    if seen.insert("auto".to_string()) {
        models.push(ModelInfo {
            id: "auto".to_string(),
            name: "Auto (智能选择)".to_string(),
            provider: "vortex".to_string(),
            context_window: Some(200000),
        });
    }

    Ok(models)
}

/// 获取备份目录。
fn get_backup_dir() -> Result<PathBuf, String> {
    let home = detect::get_home_dir().ok_or_else(|| "无法获取用户主目录".to_string())?;
    Ok(home.join(".vortex").join("agent_backups"))
}
