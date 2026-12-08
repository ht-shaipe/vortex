//! 网关运行信息 Tauri 命令。
//!
//! 向前端暴露网关的 base 地址（scheme://host:port），使前端请求与
//! TLS 配置（VORTEX_TLS）保持同步，无需各处硬编码协议。

use vortex_gateway::AppState;

/// 返回网关 base 地址（如 `https://loc.htui.cc:10169`）。
///
/// 前端启动时调用一次，用于初始化 axios / SSE / 健康检查的目标地址。
/// 双端口模式下 TLS 开启时前端优先走 HTTPS 端口：
/// - 自定义证书 + 接入域名（公共 CA，如 Let's Encrypt）：用 `https://{域名}:{https端口}`，
///   证书与域名匹配且被公共根信任，webview 零配置可用（localhost 不在证书 SAN 内，不可用）；
/// - 自签模式：用 `https://localhost:{https端口}`（SAN 含 localhost，本地 CA 已装入钥匙串）。
#[tauri::command]
pub async fn gateway_base_url(state: tauri::State<'_, std::sync::Arc<AppState>>) -> Result<String, String> {
    let cfg = &state.config;
    if cfg.tls_enabled {
        if cfg.tls_cert.is_some() {
            if let Some(domain) = cfg.tls_domain.as_deref() {
                if !domain.is_empty() {
                    return Ok(format!("https://{}:{}", domain, cfg.tls_https_port));
                }
            }
        }
        Ok(format!("https://localhost:{}", cfg.tls_https_port))
    } else {
        Ok(format!("http://localhost:{}", cfg.port))
    }
}
