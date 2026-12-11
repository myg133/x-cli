//! MCP Streamable HTTP 传输的端到端测试
//!
//! 只监听 `127.0.0.1:0`（回环 + 随机端口），不依赖任何外部网络。

use std::collections::BTreeMap;
use std::sync::Arc;
use tokio::net::TcpListener;
use x_cli_core::ir::{ApiSpec, Workflow};
use x_cli_core::parse_openapi_str;
use x_cli_runtime::{serve_mcp_http_with_listener, HttpCaller, Session};

const HTTPBIN: &str = include_str!("fixtures/httpbin.yaml");

fn spec() -> Arc<ApiSpec> {
    let mut s = parse_openapi_str(HTTPBIN).expect("parse httpbin");
    s.base_url = Some("http://127.0.0.1:1".to_string());
    Arc::new(s)
}

/// 起一个 HTTP transport，返回 base url 与任务句柄
async fn spawn_http() -> (String, tokio::task::JoinHandle<()>) {
    let listener = TcpListener::bind("127.0.0.1:0").await.expect("bind");
    let addr = listener.local_addr().expect("local_addr");
    let caller = HttpCaller::new(Session::empty()).expect("caller");
    let wfs: BTreeMap<String, Arc<Workflow>> = BTreeMap::new();

    let handle = tokio::spawn(async move {
        let _ = serve_mcp_http_with_listener(listener, spec(), wfs, None, None, caller).await;
    });

    (format!("http://{addr}/mcp"), handle)
}

#[tokio::test]
async fn http_transport_answers_tools_list() {
    let (url, handle) = spawn_http().await;

    let resp = reqwest::Client::new()
        .post(&url)
        .json(&serde_json::json!({"jsonrpc":"2.0","id":1,"method":"tools/list"}))
        .send()
        .await
        .expect("request");

    assert_eq!(resp.status(), 200, "应返回 200");

    let body: serde_json::Value = resp.json().await.expect("json body");
    assert_eq!(body["jsonrpc"], "2.0");
    assert_eq!(body["id"], 1);
    let tools = body["result"]["tools"]
        .as_array()
        .unwrap_or_else(|| panic!("应有 tools 数组: {body}"));
    assert!(!tools.is_empty(), "透传的 endpoint 应变成 tool: {body}");

    handle.abort();
}

#[tokio::test]
async fn http_transport_accepts_notification_with_202() {
    let (url, handle) = spawn_http().await;

    // 没有 id 的通知不需要响应
    let resp = reqwest::Client::new()
        .post(&url)
        .json(&serde_json::json!({"jsonrpc":"2.0","method":"notifications/initialized"}))
        .send()
        .await
        .expect("request");

    assert_eq!(resp.status(), 202, "通知应返回 202 Accepted");

    handle.abort();
}

#[tokio::test]
async fn http_transport_rejects_empty_body() {
    let (url, handle) = spawn_http().await;

    let resp = reqwest::Client::new()
        .post(&url)
        .body("")
        .send()
        .await
        .expect("request");

    assert_eq!(resp.status(), 400, "空 body 应返回 400");

    handle.abort();
}

#[tokio::test]
async fn http_transport_reports_unknown_tool_error() {
    let (url, handle) = spawn_http().await;

    let resp = reqwest::Client::new()
        .post(&url)
        .json(&serde_json::json!({
            "jsonrpc":"2.0","id":7,
            "method":"tools/call",
            "params":{"name":"不存在的工具","arguments":{}}
        }))
        .send()
        .await
        .expect("request");

    let body: serde_json::Value = resp.json().await.expect("json body");
    assert_eq!(body["id"], 7);
    assert!(
        body["error"]["code"].as_i64().is_some(),
        "未知工具应返回错误码: {body}"
    );

    handle.abort();
}
