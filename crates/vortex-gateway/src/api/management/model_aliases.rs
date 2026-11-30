//! 模型别名（虚拟模型映射）管理端点。
//!
//! 别名把一个请求模型名映射到一组有序目标（provider + model + 可选连接），
//! 目标按顺序回退。端点：
//! - `GET    /api/model-aliases`：列出别名
//! - `POST   /api/model-aliases`：创建别名
//! - `PATCH  /api/model-aliases/{id}`：更新别名
//! - `DELETE /api/model-aliases/{id}`：删除别名
//! - `POST   /api/model-aliases/auto-generate`：按模型家族自动生成
//! - `POST   /api/model-aliases/reorder`：批量调整排序
//!
//! 同步 DB 操作通过 `spawn_blocking` 移至阻塞线程池，避免阻塞 actix async runtime。

use actix_web::{web, HttpResponse};
use serde_json::json;
use crate::AppState;

/// 处理 `GET /api/model-aliases`，按排序权重列出全部别名。
pub async fn list_aliases(state: web::Data<std::sync::Arc<AppState>>) -> HttpResponse {
    let pool = state.db_pool.clone();
    let result = tokio::task::spawn_blocking(move || -> Result<serde_json::Value, String> {
        let conn = vortex_store::db::core::get_conn(&pool).map_err(|e| e.to_string())?;
        vortex_store::db::model_aliases::list(&conn)
            .map(|aliases| json!({ "aliases": aliases }))
            .map_err(|e| e.to_string())
    })
    .await;
    match result {
        Ok(Ok(v)) => HttpResponse::Ok().json(v),
        Ok(Err(e)) => HttpResponse::InternalServerError().json(json!({ "error": e })),
        Err(e) => HttpResponse::InternalServerError().json(json!({ "error": e.to_string() })),
    }
}

/// 处理 `POST /api/model-aliases`，创建别名。
pub async fn create_alias(
    state: web::Data<std::sync::Arc<AppState>>,
    body: web::Json<vortex_store::db::models::CreateModelAlias>,
) -> HttpResponse {
    let pool = state.db_pool.clone();
    let req = body.into_inner();
    let result = tokio::task::spawn_blocking(move || -> Result<vortex_store::db::models::ModelAlias, String> {
        let conn = vortex_store::db::core::get_conn(&pool).map_err(|e| e.to_string())?;
        vortex_store::db::model_aliases::create(&conn, &req).map_err(|e| e.to_string())
    })
    .await;
    match result {
        Ok(Ok(alias)) => HttpResponse::Ok().json(alias),
        Ok(Err(e)) => HttpResponse::BadRequest().json(json!({ "error": e })),
        Err(e) => HttpResponse::InternalServerError().json(json!({ "error": e.to_string() })),
    }
}

/// 处理 `PATCH /api/model-aliases/{id}`，按字段增量更新别名。
pub async fn update_alias(
    state: web::Data<std::sync::Arc<AppState>>,
    path: web::Path<String>,
    body: web::Json<vortex_store::db::models::UpdateModelAlias>,
) -> HttpResponse {
    let id = path.into_inner();
    let pool = state.db_pool.clone();
    let req = body.into_inner();
    let result = tokio::task::spawn_blocking(move || -> Result<Option<vortex_store::db::models::ModelAlias>, String> {
        let conn = vortex_store::db::core::get_conn(&pool).map_err(|e| e.to_string())?;
        vortex_store::db::model_aliases::update(&conn, &id, &req).map_err(|e| e.to_string())
    })
    .await;
    match result {
        Ok(Ok(Some(alias))) => HttpResponse::Ok().json(alias),
        Ok(Ok(None)) => HttpResponse::NotFound().json(json!({ "error": "Alias not found" })),
        Ok(Err(e)) => HttpResponse::BadRequest().json(json!({ "error": e })),
        Err(e) => HttpResponse::InternalServerError().json(json!({ "error": e.to_string() })),
    }
}

/// 处理 `DELETE /api/model-aliases/{id}`，删除别名。
pub async fn delete_alias(
    state: web::Data<std::sync::Arc<AppState>>,
    path: web::Path<String>,
) -> HttpResponse {
    let id = path.into_inner();
    let pool = state.db_pool.clone();
    let result = tokio::task::spawn_blocking(move || -> Result<(), String> {
        let conn = vortex_store::db::core::get_conn(&pool).map_err(|e| e.to_string())?;
        vortex_store::db::model_aliases::delete(&conn, &id).map_err(|e| e.to_string())
    })
    .await;
    match result {
        Ok(Ok(())) => HttpResponse::Ok().json(json!({ "ok": true })),
        Ok(Err(e)) => HttpResponse::BadRequest().json(json!({ "error": e })),
        Err(e) => HttpResponse::InternalServerError().json(json!({ "error": e.to_string() })),
    }
}

/// 自动归纳：读取所有活跃连接的模型，按家族分组生成虚拟别名。
///
/// 流程：删除所有 source='auto' 的旧别名 → 遍历活跃连接收集模型 →
/// 按家族分组 → 批量创建新别名（跳过与 manual 同名的）。
pub async fn auto_generate(state: web::Data<std::sync::Arc<AppState>>) -> HttpResponse {
    let pool = state.db_pool.clone();
    let enc_key = state.encryption_key.clone();
    let result = tokio::task::spawn_blocking(move || -> Result<serde_json::Value, String> {
        let conn = vortex_store::db::core::get_conn(&pool).map_err(|e| e.to_string())?;
        let groups = vortex_router::providers::auto_grouping::run_auto_grouping(&conn, &enc_key)
            .map_err(|e| e.to_string())?;
        Ok(json!({ "total": groups.len() }))
    })
    .await;
    match result {
        Ok(Ok(v)) => HttpResponse::Ok().json(v),
        Ok(Err(e)) => HttpResponse::InternalServerError().json(json!({ "error": e })),
        Err(e) => HttpResponse::InternalServerError().json(json!({ "error": e.to_string() })),
    }
}
/// 批量重排序模型别名。
/// 请求体: `{ "orders": [{ "id": "...", "sortOrder": 10 }, ...] }`
pub async fn reorder_aliases(
    state: web::Data<std::sync::Arc<AppState>>,
    body: web::Json<ReorderRequest>,
) -> HttpResponse {
    let pool = state.db_pool.clone();
    let orders: Vec<(String, i64)> = body.into_inner().orders
        .into_iter()
        .map(|o| (o.id, o.sort_order))
        .collect();
    let result = tokio::task::spawn_blocking(move || -> Result<(), String> {
        let conn = vortex_store::db::core::get_conn(&pool).map_err(|e| e.to_string())?;
        vortex_store::db::model_aliases::batch_reorder(&conn, &orders).map_err(|e| e.to_string())
    })
    .await;
    match result {
        Ok(Ok(())) => HttpResponse::Ok().json(json!({ "ok": true })),
        Ok(Err(e)) => HttpResponse::BadRequest().json(json!({ "error": e })),
        Err(e) => HttpResponse::InternalServerError().json(json!({ "error": e.to_string() })),
    }
}

/// 批量重排序请求体：`orders` 中的每项包含别名 ID 与新的排序权重。
#[derive(serde::Deserialize)]
pub struct ReorderRequest {
    pub orders: Vec<ReorderItem>,
}

/// 单个排序项；`sort_order` 越大越靠前。
#[derive(serde::Deserialize)]
pub struct ReorderItem {
    pub id: String,
    pub sort_order: i64,
}

/// 批量启用/禁用模型别名。
/// 请求体: `{ "ids": ["..."], "isActive": true }`
pub async fn batch_set_active(
    state: web::Data<std::sync::Arc<AppState>>,
    body: web::Json<BatchSetActiveRequest>,
) -> HttpResponse {
    let BatchSetActiveRequest { ids, is_active } = body.into_inner();
    let pool = state.db_pool.clone();
    let result = tokio::task::spawn_blocking(move || -> Result<(), String> {
        let conn = vortex_store::db::core::get_conn(&pool).map_err(|e| e.to_string())?;
        vortex_store::db::model_aliases::batch_set_active(&conn, &ids, is_active)
            .map_err(|e| e.to_string())
    })
    .await;
    match result {
        Ok(Ok(())) => HttpResponse::Ok().json(json!({ "ok": true })),
        Ok(Err(e)) => HttpResponse::BadRequest().json(json!({ "error": e })),
        Err(e) => HttpResponse::InternalServerError().json(json!({ "error": e.to_string() })),
    }
}

/// 批量启用/禁用请求体。
#[derive(serde::Deserialize)]
pub struct BatchSetActiveRequest {
    pub ids: Vec<String>,
    pub is_active: bool,
}
