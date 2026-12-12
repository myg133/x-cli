//! MCP Streamable HTTP 传输
//!
//! 只实现**最小可用子集**：`POST /mcp` 收一条 JSON-RPC 请求，回一条 JSON 响应。
//!
//! 明确不支持（也不是本阶段目标）：
//!
//! - **SSE 流式响应**：工具调用天然是请求/响应模式，长任务会一直占着这个请求直到完成。
//!   真正的流式需要会话状态与 `Mcp-Session-Id` 管理，等有客户端明确要求再做。
//! - **GET 建立事件流**、断线重连、`Last-Event-ID` 续传。
//!
//! 会话是无状态的：每个请求独立处理，不校验 `initialize` 握手顺序。这一点比 MCP 规范宽松，
//! 好处是任何客户端"CURile 一下就能用"，坏处是不能依赖服务端记住会话。

use crate::http::HttpCaller;
use crate::mcp_transport::{build_all_workflows, handle_mcp_line, parse_mcp_id};
use crate::workflow_executor::WorkflowExecutor;
use axum::body::Bytes;
use axum::extract::State;
use axum::http::{header, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::routing::post;
use axum::Router;
use std::collections::BTreeMap;
use std::sync::Arc;
use tokio::net::TcpListener;
use x_cli_core::ir::{ApiSpec, CliSpec, Workflow};
use x_cli_core::protocol::RpcResponse;

struct HttpState {
    spec: Arc<ApiSpec>,
    all_workflows: BTreeMap<String, Arc<Workflow>>,
    user_workflows: BTreeMap<String, Arc<Workflow>>,
    cli_spec: Option<Arc<CliSpec>>,
    executor: Arc<WorkflowExecutor>,
}

/// 启动 MCP Streamable HTTP 服务（监听 `addr`，路由 `POST /mcp`）
///
/// 返回的 future 在服务被关闭前不会结束；绑定失败会立刻返回错误。
pub async fn serve_mcp_http(
    addr: &str,
    spec: Arc<ApiSpec>,
    workflows: BTreeMap<String, Arc<Workflow>>,
    cli_spec: Option<Arc<CliSpec>>,
    base_url: Option<String>,
    caller: HttpCaller,
) -> anyhow::Result<()> {
    let listener = TcpListener::bind(addr).await?;
    serve_mcp_http_with_listener(listener, spec, workflows, cli_spec, base_url, caller).await
}

/// 用已绑定的监听器启动服务。
///
/// 拆出来是为了测试能先 `bind("127.0.0.1:0")` 拿到真实端口，再交给服务。
pub async fn serve_mcp_http_with_listener(
    listener: TcpListener,
    spec: Arc<ApiSpec>,
    workflows: BTreeMap<String, Arc<Workflow>>,
    cli_spec: Option<Arc<CliSpec>>,
    base_url: Option<String>,
    caller: HttpCaller,
) -> anyhow::Result<()> {
    let all_workflows = build_all_workflows(&spec, &workflows);
    let executor = Arc::new(WorkflowExecutor::new(
        spec.clone(),
        all_workflows.clone(),
        base_url,
        caller,
    ));

    let state = Arc::new(HttpState {
        spec,
        all_workflows,
        user_workflows: workflows,
        cli_spec,
        executor,
    });

    let app = Router::new().route("/mcp", post(handle)).with_state(state);
    let local = listener.local_addr()?;
    tracing::info!(%local, "x-cli MCP HTTP transport ready (POST /mcp)");

    axum::serve(listener, app).await?;
    Ok(())
}

async fn handle(State(state): State<Arc<HttpState>>, body: Bytes) -> Response {
    let Ok(text) = std::str::from_utf8(&body) else {
        return (StatusCode::BAD_REQUEST, "body is not valid utf-8").into_response();
    };
    let line = text.trim();
    if line.is_empty() {
        return (StatusCode::BAD_REQUEST, "empty body").into_response();
    }

    // HTTP 无状态：不校验 initialize 顺序，直接交给同一个处理函数
    let mut initialized = true;
    let outcome = handle_mcp_line(
        line,
        &state.spec,
        &state.all_workflows,
        &state.user_workflows,
        state.cli_spec.as_deref(),
        &state.executor,
        &mut initialized,
    )
    .await;

    let response = match outcome {
        Ok(Some(resp)) => resp,
        // notification：没有 id，不需要回复
        Ok(None) => return StatusCode::ACCEPTED.into_response(),
        Err(err) => RpcResponse {
            jsonrpc: "2.0".to_string(),
            id: parse_mcp_id(line),
            result: None,
            error: Some(err),
        },
    };

    match serde_json::to_string(&response) {
        Ok(json) => ([(header::CONTENT_TYPE, "application/json")], json).into_response(),
        Err(_) => StatusCode::INTERNAL_SERVER_ERROR.into_response(),
    }
}
