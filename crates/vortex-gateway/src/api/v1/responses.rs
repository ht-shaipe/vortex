//! POST /v1/responses OpenAI Responses API 兼容端点
//!
//! 该端点为 Codex 等客户端提供 OpenAI Responses API 兼容层。
//! Responses API 是 OpenAI 推出的新一代 API 格式，与 Chat Completions API 有所不同。
//! 本模块负责将 Responses 请求转换为内部 [`ProxyRequest`]，复用现有代理引擎，
//! 再将响应转换回 Responses API 格式。

use actix_web::{web, HttpRequest, HttpResponse};
use futures::StreamExt;
use serde_json::json;
use std::sync::Arc;

use vortex_store::db::models::ProxyRequest;
use vortex_router::proxy::sse::SseStream;
use crate::AppState;

/// 处理 POST /v1/responses 请求。
///
/// 将 Responses API 格式请求转换为内部 ProxyRequest，复用代理引擎处理，
/// 再将响应转换回 Responses API 格式。
///
/// - `state`：应用全局状态
/// - `body`：Responses API 格式的 JSON 请求体
/// - `req`：原始 HTTP 请求（用于提取鉴权头）
/// - 返回值：`HttpResponse`，Responses API 格式的 JSON 或 SSE 流
pub async fn responses(
    state: web::Data<Arc<AppState>>,
    body: web::Json<serde_json::Value>,
    req: HttpRequest,
) -> HttpResponse {
    let body_inner = body.into_inner();

    // 解析 Responses API 请求
    let request = match parse_responses_request(&body_inner, &req) {
        Ok(r) => r,
        Err(e) => return super::openai_error_response(&e),
    };

    // 引擎无内部可变性，直接借用处理请求（避免锁守卫跨 await）
    let upstream_client = crate::create_awc_client();

    let app_state: &AppState = &*state;
    match app_state
        .proxy_engine
        .handle_request(app_state, &upstream_client, request)
        .await
    {
        Ok(vortex_router::proxy::engine::ProxyOutput::Response(body)) => {
            // 非流式：转换为 Responses API 格式
            match convert_to_responses_format(&body, &body_inner) {
                Ok(response) => HttpResponse::Ok().json(response),
                Err(e) => super::openai_error_response(&e),
            }
        }
        Ok(vortex_router::proxy::engine::ProxyOutput::Stream(stream)) => {
            // 流式：转换为 Responses API SSE 格式
            convert_to_responses_stream(stream, &body_inner)
        }
        Err(e) => super::openai_error_response(&e),
    }
}

/// 解析 Responses API 请求为内部 ProxyRequest。
///
/// Responses API 使用 `input` 字段而非 `messages`，支持多种输入格式：
/// - 字符串：简单文本输入
/// - 消息数组：包含 role/content 的结构化输入
/// - 工具调用结果：function_call_output 等
fn parse_responses_request(
    body: &serde_json::Value,
    req: &HttpRequest,
) -> vortex_store::error::Result<ProxyRequest> {
    // 提取模型名（必填）
    let model = body
        .get("model")
        .and_then(|v| v.as_str())
        .ok_or_else(|| vortex_store::error::AppError::BadRequest("model is required".into()))?
        .to_string();

    // 提取流式标志
    let stream = body
        .get("stream")
        .and_then(|v| v.as_bool())
        .unwrap_or(false);

    // 提取 API 密钥
    let api_key = req
        .headers()
        .get("Authorization")
        .and_then(|v| v.to_str().ok())
        .and_then(|v| v.strip_prefix("Bearer "))
        .map(|s| s.to_string());

    // 将 Responses input 转换为 Chat messages 格式
    let messages = convert_input_to_messages(body)?;

    // 构造 Chat Completions 格式的请求体
    let chat_body = build_chat_request(body, &messages)?;

    Ok(ProxyRequest {
        model,
        messages: chat_body,
        stream,
        temperature: body.get("temperature").and_then(|v| v.as_f64()),
        max_tokens: body.get("max_output_tokens").and_then(|v| v.as_i64()),
        top_p: body.get("top_p").and_then(|v| v.as_f64()),
        api_key,
        agent: super::detect_agent(req.headers()),
        source_format: "responses".to_string(),
        extra: json!({
            "original_format": "responses",
            "tools": body.get("tools").cloned().unwrap_or(json!([])),
            "tool_choice": body.get("tool_choice").cloned().unwrap_or(json!("auto")),
        }),
        saved_tokens: 0,
    })
}

/// 将 Responses API 的 input 转换为 Chat messages 格式。
///
/// Responses API 的 input 可以是：
/// - 字符串：转换为单条 user 消息
/// - 数组：包含多种类型的输入项
fn convert_input_to_messages(body: &serde_json::Value) -> vortex_store::error::Result<serde_json::Value> {
    let input = body.get("input").ok_or_else(|| {
        vortex_store::error::AppError::BadRequest("input is required".into())
    })?;

    let mut messages = if let Some(text) = input.as_str() {
        // 字符串输入：转换为单条 user 消息
        json!([
            {
                "role": "user",
                "content": text
            }
        ])
    } else if let Some(items) = input.as_array() {
        // 数组输入：逐项转换
        let mut msgs: Vec<serde_json::Value> = Vec::new();
        for item in items {
            let Some(msg) = convert_input_item(item)? else {
                continue;
            };
            // 合并连续 function_call：Codex 并行工具调用会连发多个 function_call 项，
            // 若每个都单独转成一条 assistant.tool_calls 消息，会得到
            // assistant(a) → assistant(b) → tool(a) → tool(b)，不符合 Chat 规范
            // （tool 结果必须紧跟发起调用的那条 assistant 消息），部分上游会错乱。
            // 这里把连续的调用并入同一条 assistant 消息的 tool_calls 数组。
            if msg.get("tool_calls").is_some()
                && let Some(last) = msgs.last_mut()
                && last.get("role").and_then(|r| r.as_str()) == Some("assistant")
            {
                if let Some(dst) = last.get_mut("tool_calls").and_then(|t| t.as_array_mut())
                    && let Some(src) = msg.get("tool_calls").and_then(|t| t.as_array())
                {
                    dst.extend(src.iter().cloned());
                    continue;
                }
                // 上一条 assistant 是纯文本消息（如模型先输出文本再发起调用）：挂上 tool_calls
                if let Some(last_obj) = last.as_object_mut()
                    && let Some(calls) = msg.get("tool_calls").cloned()
                {
                    last_obj.insert("tool_calls".to_string(), calls);
                    continue;
                }
            }
            msgs.push(msg);
        }
        json!(msgs)
    } else {
        return Err(vortex_store::error::AppError::BadRequest(
            "input must be a string or array".into(),
        ));
    };

    // Responses API 的 instructions 等价于系统提示词，Codex 每轮都会携带
    // base_instructions（实测约 984 字节）；旧实现只读 input 导致系统提示词全部丢失，
    // 模型失去角色与约束，容易在多轮工具调用后直接空结束、不给最终总结。
    // 上游角色白名单含 system 但不含 developer，因此这里统一用 system。
    if let Some(instructions) = body.get("instructions").and_then(|v| v.as_str())
        && !instructions.trim().is_empty()
        && let Some(arr) = messages.as_array_mut()
    {
        arr.insert(0, json!({ "role": "system", "content": instructions }));
    }

    Ok(messages)
}

/// 转换单个 input 项为 message 格式。
///
/// 支持的 input 类型：
/// - message：直接转换为消息
/// - function_call_output：转换为 tool 角色消息
/// - 其他类型：暂不支持
fn convert_input_item(item: &serde_json::Value) -> vortex_store::error::Result<Option<serde_json::Value>> {
    let item_type = item.get("type").and_then(|t| t.as_str()).unwrap_or("");

    match item_type {
        "message" => {
            // 消息类型：提取 role 和 content
            let role = item
                .get("role")
                .and_then(|r| r.as_str())
                .unwrap_or("user");
            let content = item.get("content").ok_or_else(|| {
                vortex_store::error::AppError::BadRequest("message content is required".into())
            })?;

            // content 可以是字符串或数组
            let content_value = if let Some(text) = content.as_str() {
                json!(text)
            } else if let Some(parts) = content.as_array() {
                // 内容数组：提取文本部分
                let texts: Vec<_> = parts
                    .iter()
                    .filter_map(|p| {
                        if matches!(
                            p.get("type").and_then(|t| t.as_str()),
                            Some("input_text" | "output_text")
                        ) {
                            p.get("text").and_then(|t| t.as_str()).map(|s| s.to_string())
                        } else {
                            None
                        }
                    })
                    .collect();
                json!(texts.join("\n"))
            } else {
                content.clone()
            };

            Ok(Some(json!({
                "role": role,
                "content": content_value
            })))
        }
        "function_call" => {
            // 上一轮模型发起的工具调用：还原为 Chat 的 assistant.tool_calls 消息。
            // 为什么：Codex 多轮工具调用会把上一轮的 function_call 放回 input，
            // 若跳过，模型看不到自己调过什么工具，第二轮会重复调用或答非所问。
            let call_id = item.get("call_id").and_then(|c| c.as_str()).unwrap_or("");
            let name = item.get("name").and_then(|n| n.as_str()).unwrap_or("");
            let arguments = item.get("arguments").and_then(|a| a.as_str()).unwrap_or("{}");

            Ok(Some(json!({
                "role": "assistant",
                "content": null,
                "tool_calls": [{
                    "id": call_id,
                    "type": "function",
                    "function": {
                        "name": name,
                        "arguments": arguments
                    }
                }]
            })))
        }
        "function_call_output" => {
            // 工具调用结果：转换为 tool 角色消息
            let call_id = item.get("call_id").and_then(|c| c.as_str()).ok_or_else(|| {
                vortex_store::error::AppError::BadRequest("function_call_output requires call_id".into())
            })?;
            let output = item.get("output").and_then(|o| o.as_str()).unwrap_or("");

            Ok(Some(json!({
                "role": "tool",
                "tool_call_id": call_id,
                "content": output
            })))
        }
        _ => {
            // 其他类型暂不支持，跳过
            Ok(None)
        }
    }
}

/// 构建 Chat Completions 格式的请求体。
///
/// 将 Responses API 的参数转换为 Chat Completions 格式，
/// 保留 tools、tool_choice 等字段。
fn build_chat_request(
    original: &serde_json::Value,
    messages: &serde_json::Value,
) -> vortex_store::error::Result<serde_json::Value> {
    let mut chat_body = json!({
        "model": original.get("model").cloned().unwrap_or(json!("")),
        "messages": messages,
        "stream": original.get("stream").cloned().unwrap_or(json!(false)),
    });

    // 复制可选参数
    if let Some(temp) = original.get("temperature") {
        chat_body["temperature"] = temp.clone();
    }
    if let Some(top_p) = original.get("top_p") {
        chat_body["top_p"] = top_p.clone();
    }
    if let Some(max_tokens) = original.get("max_output_tokens") {
        chat_body["max_tokens"] = max_tokens.clone();
    }

    // 复制工具相关字段（Responses 的扁平 tools 需转成 Chat 的 function 包裹结构）
    if let Some(tools) = original.get("tools") {
        chat_body["tools"] = normalize_responses_tools(tools);
    }
    if let Some(tool_choice) = original.get("tool_choice") {
        chat_body["tool_choice"] = normalize_responses_tool_choice(tool_choice);
    }

    Ok(chat_body)
}

/// 将 Responses API 的 `tools` 转换为 Chat Completions 格式。
///
/// 为什么：Responses API 的 function 工具是扁平结构
/// `{"type":"function","name":"x","description":"...","parameters":{...}}`，
/// 而 Chat Completions 要求 `{"type":"function","function":{...}}`。
/// Codex 等客户端按 Responses 规范发送，原样透传会被上游拒绝：
/// `'function' is a required property, expected an object - 'tools.0'`。
///
/// Responses 专有工具类型（custom / web_search 等）无法映射到 Chat 格式，
/// 直接丢弃，避免上游报未知的 `type`。
fn normalize_responses_tools(tools: &serde_json::Value) -> serde_json::Value {
    let Some(arr) = tools.as_array() else {
        return tools.clone();
    };

    let mut normalized = Vec::with_capacity(arr.len());
    for tool in arr {
        let Some(obj) = tool.as_object() else {
            continue;
        };
        if obj.get("type").and_then(|t| t.as_str()) != Some("function") {
            continue;
        }
        // 已是 Chat 格式（含 function 对象）则原样保留
        if obj.contains_key("function") {
            normalized.push(tool.clone());
            continue;
        }
        // Responses 扁平格式 → Chat 的 function 包裹
        let Some(name) = obj.get("name").and_then(|n| n.as_str()) else {
            continue;
        };
        let mut func = serde_json::Map::new();
        func.insert("name".to_string(), json!(name));
        for key in ["description", "parameters", "strict"] {
            if let Some(v) = obj.get(key) {
                func.insert(key.to_string(), v.clone());
            }
        }
        normalized.push(json!({
            "type": "function",
            "function": func
        }));
    }

    json!(normalized)
}

/// 将 Responses API 的 `tool_choice` 转换为 Chat Completions 格式。
///
/// Responses 的 `{"type":"function","name":"x"}` 需改为
/// `{"type":"function","function":{"name":"x"}}`；字符串形式（auto/required/none）原样保留。
fn normalize_responses_tool_choice(choice: &serde_json::Value) -> serde_json::Value {
    if let Some(obj) = choice.as_object()
        && obj.get("type").and_then(|t| t.as_str()) == Some("function")
        && !obj.contains_key("function")
        && let Some(name) = obj.get("name").and_then(|n| n.as_str())
    {
        return json!({
            "type": "function",
            "function": { "name": name }
        });
    }
    choice.clone()
}

/// 将 Chat Completions 的 usage 映射为 Responses API 的 usage。
///
/// 为什么：Codex 解析 `ResponseCompleted` 时 `input_tokens` 为必填字段，
/// 而 Chat 上游给的是 `prompt_tokens` / `completion_tokens`，且流式末包可能没有 usage。
/// 因此统一补齐 `input_tokens` / `output_tokens` / `total_tokens` 及 details，
/// 缺失时返回全零对象，避免 `missing field input_tokens` 导致流被判失败。
fn to_responses_usage(chat_usage: Option<&serde_json::Value>) -> serde_json::Value {
    let as_i64 = |v: Option<&serde_json::Value>| -> i64 {
        v.and_then(|x| x.as_i64().or_else(|| x.as_f64().map(|f| f as i64)))
            .unwrap_or(0)
    };
    let u = chat_usage.filter(|v| v.is_object());
    let get = |key: &str| as_i64(u.and_then(|v| v.get(key)));

    let input_tokens = get("prompt_tokens").max(get("input_tokens"));
    let output_tokens = get("completion_tokens").max(get("output_tokens"));
    let total_tokens = get("total_tokens").max(input_tokens + output_tokens);
    let cached_tokens = as_i64(
        u.and_then(|v| v.get("prompt_tokens_details"))
            .or_else(|| u.and_then(|v| v.get("input_tokens_details")))
            .and_then(|d| d.get("cached_tokens")),
    );
    let reasoning_tokens = as_i64(
        u.and_then(|v| v.get("completion_tokens_details"))
            .or_else(|| u.and_then(|v| v.get("output_tokens_details")))
            .and_then(|d| d.get("reasoning_tokens")),
    );

    json!({
        "input_tokens": input_tokens,
        "input_tokens_details": {"cached_tokens": cached_tokens},
        "output_tokens": output_tokens,
        "output_tokens_details": {"reasoning_tokens": reasoning_tokens},
        "total_tokens": total_tokens
    })
}

/// 将 Chat Completions 响应转换为 Responses API 格式。
///
/// Responses API 响应结构包含：
/// - id：响应 ID
/// - output：输出项数组
/// - status：完成状态
/// - 其他元数据
fn convert_to_responses_format(
    chat_response: &serde_json::Value,
    original_request: &serde_json::Value,
) -> vortex_store::error::Result<serde_json::Value> {
    // 生成响应 ID
    let response_id = format!("resp_{}", uuid::Uuid::new_v4().to_string().replace("-", ""));

    // 提取 choices
    let choices = chat_response
        .get("choices")
        .and_then(|c| c.as_array())
        .ok_or_else(|| {
            vortex_store::error::AppError::Provider("Invalid chat response format".into())
        })?;

    // 转换 choices 为 output 项
    let mut output_items = Vec::new();
    for choice in choices {
        let message = choice.get("message").ok_or_else(|| {
            vortex_store::error::AppError::Provider("Missing message in choice".into())
        })?;

        // 文本输出项：仅在有内容时输出，避免工具调用轮多出空消息。
        // 推理模型可能只给 reasoning_content（content 为空/纯空白），此时用推理内容兜底，
        // 否则 output 为空会让 Codex 判定“无回复”直接结束回合。
        let content = message
            .get("content")
            .and_then(|c| c.as_str())
            .filter(|s| !s.trim().is_empty())
            .or_else(|| {
                message
                    .get("reasoning_content")
                    .and_then(|c| c.as_str())
                    .filter(|s| !s.trim().is_empty())
            })
            .unwrap_or("");
        if !content.is_empty() {
            output_items.push(json!({
                "type": "message",
                "id": format!("msg_{}", uuid::Uuid::new_v4().to_string().replace("-", "")),
                "status": "completed",
                "role": "assistant",
                "content": [
                    {
                        "type": "output_text",
                        "text": content
                    }
                ]
            }));
        }

        // 工具调用按 Responses API 规范作为 output 顶层项，而不是塞进 message.content。
        // 为什么：Codex 从 output 数组读取 function_call 项发起工具执行；
        // 放进 message.content 会导致工具调用被静默忽略。
        if let Some(tool_calls) = message.get("tool_calls").and_then(|t| t.as_array()) {
            for call in tool_calls {
                let call_id = call.get("id").and_then(|i| i.as_str()).unwrap_or("");
                let function = call.get("function").ok_or_else(|| {
                    vortex_store::error::AppError::Provider("Missing function in tool call".into())
                })?;
                let name = function.get("name").and_then(|n| n.as_str()).unwrap_or("");
                let arguments = function.get("arguments").and_then(|a| a.as_str()).unwrap_or("");

                output_items.push(json!({
                    "type": "function_call",
                    "id": format!("call_{}", uuid::Uuid::new_v4().to_string().replace("-", "")),
                    "call_id": call_id,
                    "name": name,
                    "arguments": arguments,
                    "status": "completed"
                }));
            }
        }
    }

    // 空响应保护：上游既无文本也无工具调用时不能静默返回 completed，
    // 否则 Codex 会记成“任务完成但无回复”直接结束回合。返回错误让客户端重试。
    if output_items.is_empty() {
        return Err(vortex_store::error::AppError::Provider(
            "上游返回了空响应（无文本且无工具调用），请重试".into(),
        ));
    }

    // 构造 Responses 响应
    let finish_reason = choices
        .first()
        .and_then(|c| c.get("finish_reason"))
        .and_then(|r| r.as_str())
        .unwrap_or("stop");

    let status = match finish_reason {
        "stop" => "completed",
        "length" => "incomplete",
        "tool_calls" => "completed",
        _ => "completed",
    };

    Ok(json!({
        "id": response_id,
        "object": "response",
        "created_at": chat_response.get("created").cloned().unwrap_or(json!(0)),
        "model": chat_response.get("model").cloned().unwrap_or(json!("")),
        "output": output_items,
        "status": status,
        "usage": to_responses_usage(chat_response.get("usage")),
        "temperature": chat_response.get("temperature").cloned().unwrap_or(json!(1.0)),
        "top_p": chat_response.get("top_p").cloned().unwrap_or(json!(1.0)),
        "max_output_tokens": original_request.get("max_output_tokens").cloned().unwrap_or(json!(0))
    }))
}

/// 单个流式工具调用的累积状态。
struct ToolCallAccum {
    item_id: String,
    call_id: String,
    name: String,
    arguments: String,
    /// 是否已发出 `response.output_item.added`
    announced: bool,
}

/// Responses API 流式转换的状态机。
///
/// 为什么需要累积状态：Codex 等严格客户端以 `response.completed.response.output`
/// 作为最终输出（而不是仅靠 delta 事件）。旧实现让 completed 的 output 恒为空数组，
/// 且缺 `response.created` / `sequence_number` / `item_id`，导致 Codex 收到完成事件后
/// 判定无 agent 回复、直接结束本轮对话。
struct ResponsesStreamState {
    response_id: String,
    created_at: i64,
    model: String,
    seq: u64,
    started: bool,
    text_open: bool,
    text_done: bool,
    text_item_id: String,
    text: String,
    /// 累计的 reasoning_content（推理模型可能只输出推理内容而无正文，收尾时兜底用）
    reasoning: String,
    tools: Vec<ToolCallAccum>,
    usage: Option<serde_json::Value>,
    finished: bool,
}

impl ResponsesStreamState {
    fn new(response_id: String, created_at: i64, model: String) -> Self {
        Self {
            response_id,
            created_at,
            model,
            seq: 0,
            started: false,
            text_open: false,
            text_done: false,
            text_item_id: format!("msg_{}", uuid::Uuid::new_v4().to_string().replace('-', "")),
            text: String::new(),
            reasoning: String::new(),
            tools: Vec::new(),
            usage: None,
            finished: false,
        }
    }

    /// 追加一个 Responses SSE 事件，自动补 sequence_number。
    fn emit(&mut self, buf: &mut String, event_type: &str, mut data: serde_json::Value) {
        self.seq += 1;
        if let Some(obj) = data.as_object_mut() {
            obj.insert("sequence_number".to_string(), json!(self.seq));
        }
        buf.push_str(&format!("event: {}\ndata: {}\n\n", event_type, data));
    }

    fn ensure_started(&mut self, buf: &mut String) {
        if self.started {
            return;
        }
        self.started = true;
        let resp = json!({
            "id": self.response_id,
            "object": "response",
            "created_at": self.created_at,
            "status": "in_progress",
            "model": self.model,
            "output": []
        });
        self.emit(buf, "response.created", json!({"type": "response.created", "response": resp}));
        self.emit(buf, "response.in_progress", json!({"type": "response.in_progress", "response": resp}));
    }

    fn ensure_text_open(&mut self, buf: &mut String) {
        self.ensure_started(buf);
        if self.text_open {
            return;
        }
        self.text_open = true;
        self.emit(buf, "response.output_item.added", json!({
            "type": "response.output_item.added",
            "output_index": 0,
            "item": {
                "type": "message",
                "id": self.text_item_id,
                "status": "in_progress",
                "role": "assistant",
                "content": []
            }
        }));
        self.emit(buf, "response.content_part.added", json!({
            "type": "response.content_part.added",
            "item_id": self.text_item_id,
            "output_index": 0,
            "content_index": 0,
            "part": {"type": "output_text", "text": "", "annotations": []}
        }));
    }

    fn close_text(&mut self, buf: &mut String) {
        if !self.text_open || self.text_done {
            return;
        }
        self.text_done = true;
        let text = self.text.clone();
        self.emit(buf, "response.output_text.done", json!({
            "type": "response.output_text.done",
            "item_id": self.text_item_id,
            "output_index": 0,
            "content_index": 0,
            "text": text
        }));
        self.emit(buf, "response.content_part.done", json!({
            "type": "response.content_part.done",
            "item_id": self.text_item_id,
            "output_index": 0,
            "content_index": 0,
            "part": {"type": "output_text", "text": text, "annotations": []}
        }));
        self.emit(buf, "response.output_item.done", json!({
            "type": "response.output_item.done",
            "output_index": 0,
            "item": {
                "type": "message",
                "id": self.text_item_id,
                "status": "completed",
                "role": "assistant",
                "content": [{"type": "output_text", "text": text, "annotations": []}]
            }
        }));
    }

    /// 消费一个 Chat Completions 流块，产出对应的 Responses 事件。
    fn handle_chat_chunk(&mut self, buf: &mut String, chunk: &serde_json::Value) {
        if let Some(usage) = chunk.get("usage")
            && !usage.is_null()
        {
            self.usage = Some(usage.clone());
        }
        let Some(choice) = chunk
            .get("choices")
            .and_then(|c| c.as_array())
            .and_then(|a| a.first())
        else {
            return;
        };
        let finish_reason = choice.get("finish_reason").and_then(|r| r.as_str());
        let Some(delta) = choice.get("delta") else {
            if finish_reason.is_some() {
                self.close_text(buf);
            }
            return;
        };

        // 先累计推理内容（不直接对外发事件，收尾时正文为空才兜底使用）
        if let Some(reasoning) = delta
            .get("reasoning_content")
            .or_else(|| delta.get("reasoning"))
            .and_then(|r| r.as_str())
            && !reasoning.is_empty()
        {
            self.reasoning.push_str(reasoning);
        }

        if let Some(content) = delta.get("content").and_then(|c| c.as_str())
            && !content.is_empty()
        {
            self.ensure_text_open(buf);
            self.text.push_str(content);
            self.emit(buf, "response.output_text.delta", json!({
                "type": "response.output_text.delta",
                "item_id": self.text_item_id,
                "output_index": 0,
                "content_index": 0,
                "delta": content
            }));
        }

        if let Some(tool_calls) = delta.get("tool_calls").and_then(|t| t.as_array()) {
            for call in tool_calls {
                let index = call.get("index").and_then(|i| i.as_u64()).unwrap_or(0) as usize;
                let function = call.get("function");
                let name = function
                    .and_then(|f| f.get("name"))
                    .and_then(|n| n.as_str())
                    .unwrap_or("");
                let arguments = function
                    .and_then(|f| f.get("arguments"))
                    .and_then(|a| a.as_str())
                    .unwrap_or("");
                let call_id = call.get("id").and_then(|i| i.as_str()).unwrap_or("");

                if self.tools.len() <= index {
                    self.tools.resize_with(index + 1, || ToolCallAccum {
                        item_id: format!("call_{}", uuid::Uuid::new_v4().to_string().replace('-', "")),
                        call_id: String::new(),
                        name: String::new(),
                        arguments: String::new(),
                        announced: false,
                    });
                }
                // 先释放 self.tools 的可变借用，再调用 self.emit（需要 &mut self）
                let (was_announced, item_id, call_id_owned, name_owned) = {
                    let tool = &mut self.tools[index];
                    if !call_id.is_empty() && tool.call_id.is_empty() {
                        tool.call_id = call_id.to_string();
                    }
                    if !name.is_empty() && tool.name.is_empty() {
                        tool.name = name.to_string();
                    }
                    if !arguments.is_empty() {
                        tool.arguments.push_str(arguments);
                    }
                    let was_announced = tool.announced;
                    tool.announced = true;
                    (
                        was_announced,
                        tool.item_id.clone(),
                        tool.call_id.clone(),
                        tool.name.clone(),
                    )
                };
                // 文本项固定占 output_index=0，工具统一从 1 开始。
                // 若工具先于文本到达，旧写法会让两者都占 0，Codex 按索引关联事件时错乱。
                let output_index = index + 1;
                if !was_announced {
                    self.ensure_started(buf);
                    self.emit(buf, "response.output_item.added", json!({
                        "type": "response.output_item.added",
                        "output_index": output_index,
                        "item": {
                            "type": "function_call",
                            "id": item_id,
                            "call_id": call_id_owned,
                            "name": name_owned,
                            "arguments": "",
                            "status": "in_progress"
                        }
                    }));
                }
                if !arguments.is_empty() {
                    self.emit(buf, "response.function_call_arguments.delta", json!({
                        "type": "response.function_call_arguments.delta",
                        "item_id": item_id,
                        "output_index": output_index,
                        "delta": arguments
                    }));
                }
            }
        }

        if finish_reason.is_some() {
            self.close_text(buf);
        }
    }

    /// 发出最终 `response.completed`，output 带完整文本与工具调用；幂等防重复。
    fn finish(&mut self, buf: &mut String) {
        if self.finished {
            return;
        }
        self.finished = true;
        self.ensure_started(buf);

        // 推理模型兜底：正文为空/纯空白且没有工具调用时，用累计的 reasoning_content
        // 作为最终文本输出，避免 Codex 收到空 output 直接结束回合。
        if self.tools.is_empty()
            && self.text.trim().is_empty()
            && !self.reasoning.trim().is_empty()
        {
            let reasoning = std::mem::take(&mut self.reasoning);
            self.ensure_text_open(buf);
            self.text.push_str(&reasoning);
            self.emit(buf, "response.output_text.delta", json!({
                "type": "response.output_text.delta",
                "item_id": self.text_item_id,
                "output_index": 0,
                "content_index": 0,
                "delta": reasoning
            }));
        }

        self.close_text(buf);

        let mut output = Vec::new();
        if self.text_open && !self.text.trim().is_empty() {
            output.push(json!({
                "type": "message",
                "id": self.text_item_id,
                "status": "completed",
                "role": "assistant",
                "content": [{"type": "output_text", "text": self.text, "annotations": []}]
            }));
        }
        let tools_snapshot: Vec<(String, String, String, String)> = self
            .tools
            .iter()
            .map(|t| {
                (
                    t.item_id.clone(),
                    t.call_id.clone(),
                    t.name.clone(),
                    t.arguments.clone(),
                )
            })
            .collect();
        for (index, (item_id, call_id, name, arguments)) in tools_snapshot.iter().enumerate() {
            let output_index = index + 1;
            self.emit(buf, "response.function_call_arguments.done", json!({
                "type": "response.function_call_arguments.done",
                "item_id": item_id,
                "output_index": output_index,
                "arguments": arguments
            }));
            self.emit(buf, "response.output_item.done", json!({
                "type": "response.output_item.done",
                "output_index": output_index,
                "item": {
                    "type": "function_call",
                    "id": item_id,
                    "call_id": call_id,
                    "name": name,
                    "arguments": arguments,
                    "status": "completed"
                }
            }));
            output.push(json!({
                "type": "function_call",
                "id": item_id,
                "call_id": call_id,
                "name": name,
                "arguments": arguments,
                "status": "completed"
            }));
        }

        // 空输出保护：既无文本也无工具调用时不能静默发 response.completed，
        // 否则 Codex 会判定“任务完成但无回复”（last_agent_message: null）直接停住。
        // 改为发 response.failed，让 Codex 侧明确感知失败并重试/报错。
        if output.is_empty() {
            let resp = json!({
                "id": self.response_id,
                "object": "response",
                "created_at": self.created_at,
                "status": "failed",
                "model": self.model,
                "output": [],
                "error": {
                    "code": "empty_response",
                    "message": "上游返回了空响应（无文本且无工具调用），请重试"
                },
                "usage": to_responses_usage(self.usage.as_ref())
            });
            self.emit(buf, "response.failed", json!({"type": "response.failed", "response": resp}));
            return;
        }

        let resp = json!({
            "id": self.response_id,
            "object": "response",
            "created_at": self.created_at,
            "status": "completed",
            "model": self.model,
            "output": output,
            "usage": to_responses_usage(self.usage.as_ref())
        });
        self.emit(buf, "response.completed", json!({"type": "response.completed", "response": resp}));
    }
}

/// 将 Chat Completions 流式响应转换为规范的 Responses API SSE 格式。
///
/// 一个上游 chunk 可能包含多行 `data:`，因此把所有事件拼进同一个 Bytes 输出，
/// 避免旧实现只处理首个 `data:` 行而丢弃同块内其余事件。
fn convert_to_responses_stream(
    stream: SseStream,
    original_request: &serde_json::Value,
) -> HttpResponse {
    use bytes::Bytes;
    use std::pin::Pin;
    use std::sync::{Arc, Mutex};

    let response_id = format!("resp_{}", uuid::Uuid::new_v4().to_string().replace('-', ""));
    let created_at = chrono::Utc::now().timestamp();
    let model = original_request
        .get("model")
        .and_then(|v| v.as_str())
        .unwrap_or("")
        .to_string();

    let state = Arc::new(Mutex::new(ResponsesStreamState::new(
        response_id,
        created_at,
        model,
    )));
    let state_for_map = state.clone();

    let responses_stream: Pin<Box<dyn futures::Stream<Item = Result<Bytes, std::io::Error>> + 'static>> =
        Box::pin(
            stream
                .map(move |chunk_result| {
                    let mut buf = String::new();
                    match chunk_result {
                        Ok(bytes) => {
                            if let Ok(mut st) = state_for_map.lock() {
                                for line in String::from_utf8_lossy(&bytes).lines() {
                                    if let Some(data) = line.strip_prefix("data: ") {
                                        if data == "[DONE]" {
                                            st.finish(&mut buf);
                                            break;
                                        }
                                        if let Ok(chat_chunk) =
                                            serde_json::from_str::<serde_json::Value>(data)
                                        {
                                            st.handle_chat_chunk(&mut buf, &chat_chunk);
                                        }
                                    }
                                }
                            }
                            Ok::<_, std::io::Error>(Bytes::from(buf))
                        }
                        Err(_e) => {
                            // 上游流中途出错时不能向上抛 io::Error：actix 会直接掐断 HTTP 连接，
                            // Codex 侧表现为 stream disconnected before completion。
                            // 改为补发合法的 response.completed（usage 必填）后正常收尾，
                            // 已产出的文本/工具调用仍可被客户端消费。
                            let mut buf = String::new();
                            if let Ok(mut st) = state_for_map.lock() {
                                st.finish(&mut buf);
                            }
                            Ok::<_, std::io::Error>(Bytes::from(buf))
                        }
                    }
                })
                // 上游未发 [DONE] 就 EOF 时兜底补发完成事件，保证 Codex 不会挂起
                .chain(futures::stream::once(async move {
                    let mut buf = String::new();
                    if let Ok(mut st) = state.lock() {
                        st.finish(&mut buf);
                    }
                    Ok::<_, std::io::Error>(Bytes::from(buf))
                })),
        );

    vortex_router::proxy::sse::sse_http_response(responses_stream)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Responses 扁平 function 工具必须包成 Chat 的 function 对象，否则上游报
    /// `'function' is a required property, expected an object - 'tools.0'`
    #[test]
    fn normalize_responses_tools_wraps_flat_function() {
        let tools = json!([{
            "type": "function",
            "name": "shell_command",
            "description": "run command",
            "parameters": {"type": "object", "properties": {"cmd": {"type": "string"}}},
            "strict": false
        }]);

        let got = normalize_responses_tools(&tools);
        assert_eq!(got[0]["type"], "function");
        assert_eq!(got[0]["function"]["name"], "shell_command");
        assert_eq!(got[0]["function"]["description"], "run command");
        assert_eq!(got[0]["function"]["parameters"]["type"], "object");
        assert_eq!(got[0]["function"]["strict"], false);
        assert!(got[0].get("name").is_none());
    }

    /// Responses 专有工具类型无法映射到 Chat Completions，必须过滤
    #[test]
    fn normalize_responses_tools_drops_non_function() {
        let tools = json!([
            {"type": "custom", "name": "apply_patch"},
            {"type": "web_search_preview"},
            {"type": "function", "name": "shell_command", "parameters": {}}
        ]);
        let got = normalize_responses_tools(&tools);
        assert_eq!(got.as_array().unwrap().len(), 1);
        assert_eq!(got[0]["function"]["name"], "shell_command");
    }

    /// 已是 Chat 格式的工具定义不应被二次包裹
    #[test]
    fn normalize_responses_tools_keeps_chat_format() {
        let tools = json!([{
            "type": "function",
            "function": {"name": "read_file", "parameters": {}}
        }]);
        assert_eq!(normalize_responses_tools(&tools), tools);
    }

    #[test]
    fn normalize_responses_tool_choice_function() {
        let choice = json!({"type": "function", "name": "shell_command"});
        assert_eq!(
            normalize_responses_tool_choice(&choice),
            json!({"type": "function", "function": {"name": "shell_command"}})
        );
        assert_eq!(normalize_responses_tool_choice(&json!("auto")), json!("auto"));
    }

    /// 多轮工具调用：input 中的 function_call 必须还原为 assistant.tool_calls
    #[test]
    fn convert_input_item_restores_function_call() {
        let item = json!({
            "type": "function_call",
            "call_id": "call_abc123",
            "name": "shell_command",
            "arguments": "{\"cmd\":\"ls\"}"
        });
        let msg = convert_input_item(&item).unwrap().unwrap();
        assert_eq!(msg["role"], "assistant");
        assert_eq!(msg["tool_calls"][0]["id"], "call_abc123");
        assert_eq!(msg["tool_calls"][0]["type"], "function");
        assert_eq!(msg["tool_calls"][0]["function"]["name"], "shell_command");
        assert_eq!(msg["tool_calls"][0]["function"]["arguments"], "{\"cmd\":\"ls\"}");
    }

    /// Codex 以 response.completed.response.output 作为最终回复：
    /// 文本流完成后 output 必须包含完整文本，且完成事件只发一次。
    #[test]
    fn stream_state_emits_complete_output_for_text() {
        let mut st = ResponsesStreamState::new(
            "resp_test".into(),
            0,
            "xing4.1".into(),
        );
        let mut buf = String::new();
        st.handle_chat_chunk(&mut buf, &json!({
            "choices": [{"delta": {"content": "Hello"}, "finish_reason": null}]
        }));
        st.handle_chat_chunk(&mut buf, &json!({
            "choices": [{"delta": {"content": " world"}, "finish_reason": "stop"}],
            "usage": {"prompt_tokens": 8, "completion_tokens": 4, "total_tokens": 12}
        }));
        st.finish(&mut buf);
        st.finish(&mut buf); // 幂等

        assert!(buf.contains("event: response.created\n"));
        assert!(buf.contains("event: response.output_text.delta\n"));
        assert_eq!(buf.matches("event: response.completed\n").count(), 1);
        let completed_line = buf
            .lines()
            .find(|l| l.starts_with("data: {\"type\":\"response.completed\""))
            .unwrap();
        let completed: serde_json::Value =
            serde_json::from_str(completed_line.strip_prefix("data: ").unwrap()).unwrap();
        assert_eq!(completed["response"]["output"][0]["content"][0]["text"], "Hello world");
        assert_eq!(completed["response"]["usage"]["total_tokens"], 12);
        assert_eq!(completed["response"]["usage"]["input_tokens"], 8);
        assert_eq!(completed["response"]["usage"]["output_tokens"], 4);
        assert_eq!(completed["response"]["usage"]["input_tokens_details"]["cached_tokens"], 0);
        assert!(buf.contains("\"sequence_number\""));
    }

    /// 工具调用流：completed 的 output 必须包含 function_call 项
    #[test]
    fn stream_state_emits_complete_output_for_tool_calls() {
        let mut st = ResponsesStreamState::new(
            "resp_test".into(),
            0,
            "xing4.1".into(),
        );
        let mut buf = String::new();
        st.handle_chat_chunk(&mut buf, &json!({
            "choices": [{"delta": {"tool_calls": [{
                "index": 0, "id": "call_1", "type": "function",
                "function": {"name": "shell_command", "arguments": "{\"cmd\":"}
            }]}, "finish_reason": null}]
        }));
        st.handle_chat_chunk(&mut buf, &json!({
            "choices": [{"delta": {"tool_calls": [{
                "index": 0,
                "function": {"arguments": "\"ls\"}"}
            }]}, "finish_reason": "tool_calls"}]
        }));
        st.finish(&mut buf);

        let completed_line = buf
            .lines()
            .find(|l| l.starts_with("data: {\"type\":\"response.completed\""))
            .unwrap();
        let completed: serde_json::Value =
            serde_json::from_str(completed_line.strip_prefix("data: ").unwrap()).unwrap();
        assert_eq!(completed["response"]["output"][0]["type"], "function_call");
        assert_eq!(completed["response"]["output"][0]["name"], "shell_command");
        assert_eq!(completed["response"]["output"][0]["call_id"], "call_1");
        assert_eq!(completed["response"]["output"][0]["arguments"], "{\"cmd\":\"ls\"}");
    }

    /// 上游未返回 usage 时也必须补齐 input_tokens，否则 Codex 报 missing field
    #[test]
    fn to_responses_usage_always_has_required_fields() {
        let empty = to_responses_usage(None);
        assert_eq!(empty["input_tokens"], 0);
        assert_eq!(empty["output_tokens"], 0);
        assert_eq!(empty["total_tokens"], 0);
        assert!(empty.get("input_tokens_details").is_some());
        assert!(empty.get("output_tokens_details").is_some());

        let mapped = to_responses_usage(Some(&json!({
            "prompt_tokens": 20,
            "completion_tokens": 5,
            "total_tokens": 25,
            "prompt_tokens_details": {"cached_tokens": 6},
            "completion_tokens_details": {"reasoning_tokens": 2}
        })));
        assert_eq!(mapped["input_tokens"], 20);
        assert_eq!(mapped["output_tokens"], 5);
        assert_eq!(mapped["input_tokens_details"]["cached_tokens"], 6);
        assert_eq!(mapped["output_tokens_details"]["reasoning_tokens"], 2);
    }

    /// Codex 的 instructions（系统提示词）必须作为首条 system 消息进入上游，
    /// 否则模型丢失角色与约束，多轮工具调用后容易空结束。
    #[test]
    fn instructions_become_first_system_message() {
        let body = json!({
            "instructions": "You are Codex.",
            "input": [{"type": "message", "role": "user", "content": "hi"}]
        });
        let msgs = convert_input_to_messages(&body).unwrap();
        assert_eq!(msgs[0]["role"], "system");
        assert_eq!(msgs[0]["content"], "You are Codex.");
        assert_eq!(msgs[1]["role"], "user");
    }

    /// 工具先于文本到达时，文本(output_index=0)与工具(output_index>=1)不得冲突
    #[test]
    fn tool_before_text_uses_disjoint_output_index() {
        let mut st = ResponsesStreamState::new(
            "resp_test".into(),
            1,
            "xing4.1".into(),
        );
        let mut buf = String::new();
        st.handle_chat_chunk(&mut buf, &json!({
            "choices": [{"delta": {"tool_calls": [{
                "index": 0, "id": "call_1",
                "function": {"name": "shell_command", "arguments": "{}"}
            }]}}]
        }));
        st.handle_chat_chunk(&mut buf, &json!({
            "choices": [{"delta": {"content": "done"}, "finish_reason": "stop"}]
        }));
        st.finish(&mut buf);
        let added: Vec<serde_json::Value> = buf
            .lines()
            .filter_map(|l| l.strip_prefix("data: "))
            .filter_map(|d| serde_json::from_str(d).ok())
            .filter(|v: &serde_json::Value| v["type"] == "response.output_item.added")
            .collect();
        let indexes: Vec<i64> = added.iter().map(|v| v["output_index"].as_i64().unwrap()).collect();
        assert_eq!(indexes, vec![1, 0], "工具与文本不得共用 output_index");
    }

    /// 并行工具调用：连续的 function_call 必须并入同一条 assistant 消息的 tool_calls，
    /// 且 tool 结果紧跟其后
    #[test]
    fn parallel_function_calls_merge_into_one_assistant_message() {
        let body = json!({
            "input": [
                {"type": "message", "role": "user", "content": "查一下"},
                {"type": "function_call", "call_id": "c1", "name": "shell_command", "arguments": "{\"cmd\":\"ls\"}"},
                {"type": "function_call", "call_id": "c2", "name": "shell_command", "arguments": "{\"cmd\":\"pwd\"}"},
                {"type": "function_call_output", "call_id": "c1", "output": "a\nb"},
                {"type": "function_call_output", "call_id": "c2", "output": "/tmp"}
            ]
        });
        let msgs = convert_input_to_messages(&body).unwrap();
        let arr = msgs.as_array().unwrap();
        assert_eq!(arr.len(), 4, "应为 user + assistant(2 calls) + 2 tool");
        assert_eq!(arr[1]["role"], "assistant");
        let calls = arr[1]["tool_calls"].as_array().unwrap();
        assert_eq!(calls.len(), 2);
        assert_eq!(calls[0]["id"], "c1");
        assert_eq!(calls[1]["id"], "c2");
        assert_eq!(arr[2]["role"], "tool");
        assert_eq!(arr[2]["tool_call_id"], "c1");
        assert_eq!(arr[3]["role"], "tool");
        assert_eq!(arr[3]["tool_call_id"], "c2");
    }

    /// 正文为空但带 reasoning_content 时，用推理内容兜底输出，不得发空 completed
    #[test]
    fn stream_state_falls_back_to_reasoning_when_text_empty() {
        let mut st = ResponsesStreamState::new("resp_test".into(), 0, "xing4.1".into());
        let mut buf = String::new();
        st.handle_chat_chunk(&mut buf, &json!({
            "choices": [{"delta": {"content": "\n\n", "reasoning_content": "目录里有 README.md"}, "finish_reason": null}]
        }));
        st.handle_chat_chunk(&mut buf, &json!({
            "choices": [{"delta": {}, "finish_reason": "stop"}],
            "usage": {"prompt_tokens": 10, "completion_tokens": 8, "total_tokens": 18}
        }));
        st.finish(&mut buf);
        assert!(buf.contains("event: response.completed\n"));
        assert!(!buf.contains("response.failed"));
        let completed_line = buf
            .lines()
            .find(|l| l.starts_with("data: {\"type\":\"response.completed\""))
            .unwrap();
        let completed: serde_json::Value =
            serde_json::from_str(completed_line.strip_prefix("data: ").unwrap()).unwrap();
        let text = completed["response"]["output"][0]["content"][0]["text"].as_str().unwrap();
        assert!(text.contains("目录里有 README.md"), "got: {text}");
    }

    /// 既无正文也无工具调用：发 response.failed 而非静默 completed
    #[test]
    fn stream_state_fails_on_empty_output() {
        let mut st = ResponsesStreamState::new("resp_test".into(), 0, "xing4.1".into());
        let mut buf = String::new();
        st.handle_chat_chunk(&mut buf, &json!({
            "choices": [{"delta": {"content": ""}, "finish_reason": "stop"}],
            "usage": {"prompt_tokens": 10, "completion_tokens": 1, "total_tokens": 11}
        }));
        st.finish(&mut buf);
        assert!(!buf.contains("event: response.completed\n"));
        assert!(buf.contains("event: response.failed\n"));
        let failed_line = buf
            .lines()
            .find(|l| l.starts_with("data: {\"type\":\"response.failed\""))
            .unwrap();
        let failed: serde_json::Value =
            serde_json::from_str(failed_line.strip_prefix("data: ").unwrap()).unwrap();
        assert_eq!(failed["response"]["status"], "failed");
        assert_eq!(failed["response"]["error"]["code"], "empty_response");
    }
}
