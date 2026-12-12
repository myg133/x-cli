//! MCP Streamable HTTP 传输的端到端测试
//!
//! 只监听 `127.0.0.1:0`（回环 + 随机端口），不依赖任何外部网络。

use std::collections::BTreeMap;
use std::sync::Arc;
use tokio::net::TcpListener;
use x_cli_core::ir::{ApiSpec, Workflow};
use x_cli_core::{parse_cli_spec_str, parse_openapi_str, parse_workflow_str};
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

// ───────────────────── tools/list 的过滤与分页 ─────────────────────

const BIZ_WORKFLOW: &str = r#"
name: my_biz_tool
description: 业务工具：列表并回读
steps:
  - name: list
    endpoint: echo__get__anything_path
    inputs:
      path_params:
        path: "demo"
"#;

const CLI_SPEC: &str = r#"
tools:
  - name: kubectl_get_pods
    description: 列出 Pod
    command: kubectl
    subcommand: ["get", "pods"]
    args:
      - name: namespace
        flag: --namespace
        required: true
        schema:
          name: string
          json_schema: {"type": "string"}
"#;

/// 带 1 个用户 workflow + 1 个 CLI 工具的 transport
async fn spawn_rich() -> (String, tokio::task::JoinHandle<()>) {
    let listener = TcpListener::bind("127.0.0.1:0").await.expect("bind");
    let addr = listener.local_addr().expect("local_addr");
    let caller = HttpCaller::new(Session::empty()).expect("caller");

    let wf = parse_workflow_str(BIZ_WORKFLOW).expect("parse workflow");
    let mut wfs: BTreeMap<String, Arc<Workflow>> = BTreeMap::new();
    wfs.insert(wf.name.clone(), Arc::new(wf));
    let cli = Arc::new(parse_cli_spec_str(CLI_SPEC).expect("parse cli spec"));

    let handle = tokio::spawn(async move {
        let _ = serve_mcp_http_with_listener(listener, spec(), wfs, Some(cli), None, caller).await;
    });

    (format!("http://{addr}/mcp"), handle)
}

async fn list_tools(url: &str, params: serde_json::Value) -> serde_json::Value {
    let body = serde_json::json!({
        "jsonrpc": "2.0", "id": 1, "method": "tools/list", "params": params
    });
    let resp = reqwest::Client::new()
        .post(url)
        .json(&body)
        .send()
        .await
        .expect("request");
    resp.json().await.expect("json")
}

fn names(v: &serde_json::Value) -> Vec<String> {
    v["result"]["tools"]
        .as_array()
        .expect("tools array")
        .iter()
        .map(|t| t["name"].as_str().unwrap_or("").to_string())
        .collect()
}

#[tokio::test]
async fn tools_list_default_returns_everything_without_cursor() {
    let (url, handle) = spawn_rich().await;

    let v = list_tools(&url, serde_json::json!({})).await;
    let all = names(&v);

    // httpbin 的 endpoint 全部透传 + 1 个 workflow + 1 个 cli
    assert!(all.contains(&"my_biz_tool".to_string()), "{v}");
    assert!(all.contains(&"kubectl_get_pods".to_string()), "{v}");
    assert!(all.len() > 2, "应包含透传 endpoint: {v}");
    assert!(
        v["result"].get("nextCursor").is_none(),
        "默认不应分页，也不该带 nextCursor: {v}"
    );

    handle.abort();
}

#[tokio::test]
async fn tools_list_filters_by_kind() {
    let (url, handle) = spawn_rich().await;

    let all = names(&list_tools(&url, serde_json::json!({})).await).len();

    let wf = names(&list_tools(&url, serde_json::json!({"filters": {"kind": "workflow"}})).await);
    assert_eq!(
        wf,
        vec!["my_biz_tool".to_string()],
        "kind=workflow 只应剩业务工具"
    );

    let cli = names(&list_tools(&url, serde_json::json!({"filters": {"kind": "cli"}})).await);
    assert_eq!(cli, vec!["kubectl_get_pods".to_string()], "kind=cli");

    let ep = names(&list_tools(&url, serde_json::json!({"filters": {"kind": "endpoint"}})).await);
    assert_eq!(ep.len(), all - 2, "kind=endpoint 应是剩余全部");

    handle.abort();
}

#[tokio::test]
async fn tools_list_filters_by_query() {
    let (url, handle) = spawn_rich().await;

    let v = list_tools(&url, serde_json::json!({"filters": {"query": "kubectl"}})).await;
    assert_eq!(names(&v), vec!["kubectl_get_pods".to_string()], "{v}");

    // 不区分大小写
    let v2 = list_tools(&url, serde_json::json!({"filters": {"query": "MY_BIZ"}})).await;
    assert_eq!(names(&v2), vec!["my_biz_tool".to_string()], "{v2}");

    handle.abort();
}

#[tokio::test]
async fn tools_list_filters_by_domain() {
    let (url, handle) = spawn_rich().await;

    let all = names(&list_tools(&url, serde_json::json!({})).await);
    let domain = "echo";
    let v = list_tools(&url, serde_json::json!({"filters": {"domain": domain}})).await;
    let filtered = names(&v);

    assert!(!filtered.is_empty(), "该 domain 下应有工具: {v}");
    assert!(filtered.len() < all.len(), "domain 过滤应缩小集合: {v}");
    // workflow / cli 不属于任何 domain，应被排除
    assert!(!filtered.contains(&"my_biz_tool".to_string()), "{v}");

    handle.abort();
}

#[tokio::test]
async fn tools_list_paginates_and_cursor_walks_all_pages() {
    let (url, handle) = spawn_rich().await;

    let all = names(&list_tools(&url, serde_json::json!({})).await);

    let mut seen: Vec<String> = Vec::new();
    let mut cursor: Option<String> = None;
    let mut pages = 0;

    loop {
        let mut params = serde_json::json!({ "pageSize": 2 });
        if let Some(c) = &cursor {
            params["cursor"] = serde_json::Value::String(c.clone());
        }
        let v = list_tools(&url, params).await;
        let page = names(&v);
        assert!(page.len() <= 2, "单页不应超过 pageSize: {v}");
        seen.extend(page);
        pages += 1;

        match v["result"].get("nextCursor").and_then(|c| c.as_str()) {
            Some(next) => cursor = Some(next.to_string()),
            None => break,
        }
        assert!(pages < 100, "分页不应失控");
    }

    assert_eq!(seen, all, "逐页拼接应等于全量，且顺序一致");
    assert_eq!(
        pages,
        all.len().div_ceil(2),
        "页数应为 ceil(total/pageSize)"
    );

    handle.abort();
}

#[tokio::test]
async fn tools_list_rejects_invalid_cursor() {
    let (url, handle) = spawn_rich().await;

    let v = list_tools(
        &url,
        serde_json::json!({"pageSize": 2, "cursor": "not-a-cursor"}),
    )
    .await;

    assert_eq!(v["error"]["code"], -32602, "非法 cursor 应报参数错误: {v}");

    handle.abort();
}
