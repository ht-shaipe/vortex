//! HTTPS 自定义证书管理端点（`/api/tls/*`）
//!
//! - `GET    /api/tls/custom`：查询自定义证书配置状态（auto / custom，来源 content / path）
//! - `PUT    /api/tls/custom`：上传证书与私钥 PEM 内容（设置页粘贴或选择文件后提交），
//!   持久化到应用数据目录 `<data_dir>/tls/`，用户源文件被删除/移动不影响网关
//! - `DELETE /api/tls/custom`：清除自定义证书配置，回退自动生成模式
//! - `GET    /api/tls/domain-check?domain=x`：检测证书接入域名是否已在本地绑定
//!   （/etc/hosts 条目或系统解析结果指向 127.0.0.1/::1）
//!
//! 同步 DB / 文件 / 解析操作通过 `spawn_blocking` 移至阻塞线程池，
//! 避免阻塞 actix async runtime。

use actix_web::{web, HttpResponse};
use serde::Deserialize;
use serde_json::json;
use std::sync::Arc;

use crate::AppState;

/// 应用数据目录下自定义证书的存储文件名（`<data_dir>/tls/` 内）。
const CUSTOM_CERT_FILE: &str = "custom_cert.pem";
const CUSTOM_KEY_FILE: &str = "custom_key.pem";

/// 上传自定义证书的请求体。
#[derive(Deserialize)]
pub struct UploadCertBody {
    /// PEM 证书内容（可含中间证书链）
    pub cert_pem: String,
    /// PEM 私钥内容
    pub key_pem: String,
}

/// 域名绑定检测的查询参数。
#[derive(Deserialize)]
pub struct DomainCheckQuery {
    pub domain: String,
}

/// 应用数据目录下自定义证书的存储路径。
fn custom_paths(state: &AppState) -> (std::path::PathBuf, std::path::PathBuf) {
    let dir = state.config.data_dir.join("tls");
    (dir.join(CUSTOM_CERT_FILE), dir.join(CUSTOM_KEY_FILE))
}

/// 从 settings/general 读取自定义证书相关字段。
fn read_custom_fields(
    pool: &vortex_store::db::core::DbPool,
) -> Result<(Option<String>, Option<String>, Option<String>), String> {
    let conn = vortex_store::db::core::get_conn(pool).map_err(|e| e.to_string())?;
    let general = vortex_store::db::settings::get(&conn, "settings", "general")
        .map_err(|e| e.to_string())?
        .unwrap_or(json!({}));
    let get_str = |k: &str| {
        general
            .get(k)
            .and_then(|v| v.as_str())
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty())
    };
    Ok((get_str("tls_cert_path"), get_str("tls_key_path"), get_str("tls_domain")))
}

/// 组装自定义证书状态 JSON。
fn status_json(
    cert_path: Option<String>,
    key_path: Option<String>,
    domain: Option<String>,
    custom_cert_path: &std::path::Path,
    custom_key_path: &std::path::Path,
) -> serde_json::Value {
    match (&cert_path, &key_path) {
        (Some(c), Some(k)) => {
            let is_content = *c == custom_cert_path.to_string_lossy()
                && *k == custom_key_path.to_string_lossy();
            json!({
                "mode": "custom",
                "source": if is_content { "content" } else { "path" },
                "cert_path": c,
                "key_path": k,
                "domain": domain,
            })
        }
        _ => json!({
            "mode": "auto",
            "source": serde_json::Value::Null,
            "cert_path": serde_json::Value::Null,
            "key_path": serde_json::Value::Null,
            "domain": domain,
        }),
    }
}

/// 处理 `GET /api/tls/custom`：查询自定义证书配置状态。
pub async fn get_custom_cert(state: web::Data<Arc<AppState>>) -> HttpResponse {
    let pool = state.db_pool.clone();
    let (custom_cert, custom_key) = custom_paths(&state);
    let result = tokio::task::spawn_blocking(move || -> Result<serde_json::Value, String> {
        let (cert_path, key_path, domain) = read_custom_fields(&pool)?;
        Ok(status_json(cert_path, key_path, domain, &custom_cert, &custom_key))
    })
    .await;
    match result {
        Ok(Ok(v)) => HttpResponse::Ok().json(v),
        Ok(Err(e)) => HttpResponse::InternalServerError().json(json!({ "error": e })),
        Err(e) => HttpResponse::InternalServerError().json(json!({ "error": e.to_string() })),
    }
}

/// 处理 `PUT /api/tls/custom`：校验并保存上传的证书/私钥内容到应用数据目录。
pub async fn upload_custom_cert(
    state: web::Data<Arc<AppState>>,
    body: web::Json<UploadCertBody>,
) -> HttpResponse {
    let body = body.into_inner();
    let cert_pem = body.cert_pem.trim().to_string();
    let key_pem = body.key_pem.trim().to_string();
    if cert_pem.is_empty() || key_pem.is_empty() {
        return HttpResponse::BadRequest().json(json!({ "error": "证书与私钥内容不能为空" }));
    }
    // 完整校验：证书可解析 + 私钥可解析 + 证书私钥匹配
    if let Err(e) = crate::tls::build_server_config(&cert_pem, &key_pem) {
        return HttpResponse::BadRequest().json(json!({ "error": e }));
    }

    let pool = state.db_pool.clone();
    let (custom_cert, custom_key) = custom_paths(&state);
    let result = tokio::task::spawn_blocking(move || -> Result<serde_json::Value, String> {
        // 写入应用数据目录（存在则覆盖；私钥 0600）
        let dir = custom_cert.parent().ok_or("证书目录无效")?;
        std::fs::create_dir_all(dir).map_err(|e| format!("创建证书目录失败: {}", e))?;
        std::fs::write(&custom_cert, cert_pem.as_bytes())
            .map_err(|e| format!("写入证书文件失败: {}", e))?;
        std::fs::write(&custom_key, key_pem.as_bytes())
            .map_err(|e| format!("写入私钥文件失败: {}", e))?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let _ = std::fs::set_permissions(&custom_key, std::fs::Permissions::from_mode(0o600));
        }

        // 设置页持久化指向应用数据目录内的副本（重启后由启动逻辑加载）
        let conn = vortex_store::db::core::get_conn(&pool).map_err(|e| e.to_string())?;
        let updates = json!({
            "general": {
                "tls_cert_path": custom_cert.to_string_lossy(),
                "tls_key_path": custom_key.to_string_lossy(),
            }
        });
        vortex_store::db::settings::update_settings(&conn, &updates)
            .map_err(|e| e.to_string())?;

        let (cert_path, key_path, domain) = read_custom_fields(&pool)?;
        Ok(status_json(cert_path, key_path, domain, &custom_cert, &custom_key))
    })
    .await;
    match result {
        Ok(Ok(v)) => HttpResponse::Ok().json(v),
        Ok(Err(e)) => HttpResponse::InternalServerError().json(json!({ "error": e })),
        Err(e) => HttpResponse::InternalServerError().json(json!({ "error": e.to_string() })),
    }
}

/// 处理 `DELETE /api/tls/custom`：清除自定义证书配置并删除数据目录内的副本。
pub async fn clear_custom_cert(state: web::Data<Arc<AppState>>) -> HttpResponse {
    let pool = state.db_pool.clone();
    let (custom_cert, custom_key) = custom_paths(&state);
    let result = tokio::task::spawn_blocking(move || -> Result<serde_json::Value, String> {
        // 清空设置页字段（空串视为未配置，启动逻辑回退自动生成模式）
        let conn = vortex_store::db::core::get_conn(&pool).map_err(|e| e.to_string())?;
        let updates = json!({
            "general": {
                "tls_cert_path": "",
                "tls_key_path": "",
            }
        });
        vortex_store::db::settings::update_settings(&conn, &updates)
            .map_err(|e| e.to_string())?;
        // 删除应用数据目录内的副本（尽力而为）
        let _ = std::fs::remove_file(&custom_cert);
        let _ = std::fs::remove_file(&custom_key);

        let (cert_path, key_path, domain) = read_custom_fields(&pool)?;
        Ok(status_json(cert_path, key_path, domain, &custom_cert, &custom_key))
    })
    .await;
    match result {
        Ok(Ok(v)) => HttpResponse::Ok().json(v),
        Ok(Err(e)) => HttpResponse::InternalServerError().json(json!({ "error": e })),
        Err(e) => HttpResponse::InternalServerError().json(json!({ "error": e.to_string() })),
    }
}

/// 处理 `GET /api/tls/domain-check`：检测证书接入域名是否已在本地绑定。
///
/// 双重检测：
/// 1. `/etc/hosts` 是否存在 `127.0.0.1 <domain>` 条目；
/// 2. 系统解析（getaddrinfo，含 hosts 与 DNS）结果是否指向回环地址。
///
/// 第 2 项为权威判定：只要解析到 127.0.0.1/::1 即视为已绑定（无论来自 hosts 还是 DNS A 记录）。
pub async fn domain_check(
    _state: web::Data<Arc<AppState>>,
    query: web::Query<DomainCheckQuery>,
) -> HttpResponse {
    let domain = query.domain.trim().to_string();
    if domain.is_empty() {
        return HttpResponse::BadRequest().json(json!({ "error": "域名不能为空" }));
    }

    let check_domain = domain.clone();
    let result =
        tokio::task::spawn_blocking(move || -> Result<serde_json::Value, String> {
            // 1) 检查 /etc/hosts 中的 127.0.0.1 条目
            let hosts = std::fs::read_to_string("/etc/hosts").unwrap_or_default();
            let hosts_configured = hosts.lines().any(|line| {
                let line = line.split('#').next().unwrap_or("").trim();
                if line.is_empty() {
                    return false;
                }
                let mut parts = line.split_whitespace();
                let ip = parts.next().unwrap_or("");
                let names: Vec<&str> = parts.collect();
                (ip == "127.0.0.1" || ip == "::1") && names.iter().any(|n| *n == check_domain)
            });

            // 2) 系统解析（含 hosts 与 DNS）：结果指向回环即视为已绑定
            let mut resolved_ips: Vec<String> = Vec::new();
            let mut resolves_to_loopback = false;
            match (check_domain.as_str(), 0u16).to_socket_addrs() {
                Ok(addrs) => {
                    for a in addrs {
                        let ip = a.ip().to_string();
                        if a.ip().is_loopback() {
                            resolves_to_loopback = true;
                        }
                        if !resolved_ips.contains(&ip) {
                            resolved_ips.push(ip);
                        }
                    }
                }
                Err(_) => { /* 解析失败视为未绑定 */ }
            }

            Ok(json!({
                "domain": check_domain,
                "hosts_configured": hosts_configured,
                "resolves_to_loopback": resolves_to_loopback,
                "resolved_ips": resolved_ips,
                "ok": resolves_to_loopback,
            }))
        })
        .await;
    match result {
        Ok(Ok(v)) => HttpResponse::Ok().json(v),
        Ok(Err(e)) => HttpResponse::InternalServerError().json(json!({ "error": e })),
        Err(e) => HttpResponse::InternalServerError().json(json!({ "error": e.to_string() })),
    }
}

use std::net::ToSocketAddrs;
