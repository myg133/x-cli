//! WorkflowExecutor 端到端测试
//!
//! 用本地 mock HTTP server 验证（无外部网络依赖）：
//! - InputRef 三种（$input / $steps / Static）解析
//! - 顺序执行 + 上一步响应填下步
//! - workflow.run JSON-RPC 协议

use std::collections::BTreeMap;
use std::net::SocketAddr;
use std::sync::Arc;
use tokio::io::{duplex, AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpListener;
use x_cli_core::ir::{ApiSpec, Workflow};
use x_cli_core::parse_openapi_str;
use x_cli_core::parse_workflow_str;
use x_cli_runtime::{serve, HttpCaller, Session};

const HTTPBIN: &str = include_str!("fixtures/httpbin.yaml");

fn spec_with_base(base: &str) -> Arc<ApiSpec> {
    let mut s = parse_openapi_str(HTTPBIN).expect("parse httpbin");
    s.base_url = Some(base.to_string());
    Arc::new(s)
}

fn workflow(yaml: &str) -> Arc<Workflow> {
    Arc::new(parse_workflow_str(yaml).expect("parse workflow"))
}

/// 启动本地 HTTP server，每个请求返回固定 JSON body
/// 返回 (server base url, JoinHandle)
#[allow(dead_code)]
async fn spawn_local_server(response_body: String) -> (String, tokio::task::JoinHandle<()>) {
    let listener = TcpListener::bind("127.0.0.1:0").await.expect("bind");
    let addr: SocketAddr = listener.local_addr().expect("local_addr");
    let url = format!("http://{}", addr);
    let _handle = tokio::spawn(async move {
        loop {
            let (mut socket, _) = match listener.accept().await {
                Ok(p) => p,
                Err(_) => break,
            };
            let body = response_body.clone();
            tokio::spawn(async move {
                // 简单 HTTP/1.1：读 request line（不严格解析），返回固定 body
                let mut buf = vec![0u8; 4096];
                let _ = socket.read(&mut buf).await;
                let resp = format!(
                    "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                    body.len(),
                    body
                );
                let _ = socket.write_all(resp.as_bytes()).await;
                let _ = socket.shutdown().await;
            });
        }
    });
    (url, _handle)
}

/// 构造一个回显 body 的 mock server：把请求 path 写进 body.url
async fn spawn_echo_server() -> (String, tokio::task::JoinHandle<()>) {
    let listener = TcpListener::bind("127.0.0.1:0").await.expect("bind");
    let addr: SocketAddr = listener.local_addr().expect("local_addr");
    let url = format!("http://{}", addr);
    let _handle = tokio::spawn(async move {
        loop {
            let (mut socket, _) = match listener.accept().await {
                Ok(p) => p,
                Err(_) => break,
            };
            tokio::spawn(async move {
                let mut buf = vec![0u8; 4096];
                let n = match socket.read(&mut buf).await {
                    Ok(n) => n,
                    Err(_) => return,
                };
                let req = String::from_utf8_lossy(&buf[..n]);
                // 提取第一行（"GET /path HTTP/1.1"）的 path
                let path = req
                    .lines()
                    .next()
                    .and_then(|l| l.split_whitespace().nth(1))
                    .unwrap_or("/")
                    .to_string();
                let body = serde_json::json!({
                    "args": {},
                    "data": "",
                    "files": {},
                    "form": {},
                    "headers": {},
                    "json": null,
                    "method": "GET",
                    "origin": "127.0.0.1",
                    "url": format!("http://{}{}", addr, path),
                })
                .to_string();
                let resp = format!(
                    "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                    body.len(),
                    body
                );
                let _ = socket.write_all(resp.as_bytes()).await;
                let _ = socket.shutdown().await;
            });
        }
    });
    (url, _handle)
}

/// 依次返回给定 (状态码, body) 的 server；用完后重复最后一条。
/// 用来测重试：先 500 再 200。
async fn spawn_sequence_server(
    responses: Vec<(u16, String)>,
) -> (String, tokio::task::JoinHandle<()>) {
    use std::sync::atomic::{AtomicUsize, Ordering};

    let listener = TcpListener::bind("127.0.0.1:0").await.expect("bind");
    let addr: SocketAddr = listener.local_addr().expect("local_addr");
    let url = format!("http://{}", addr);
    let counter = Arc::new(AtomicUsize::new(0));

    let handle = tokio::spawn(async move {
        loop {
            let (mut socket, _) = match listener.accept().await {
                Ok(p) => p,
                Err(_) => break,
            };
            let responses = responses.clone();
            let counter = counter.clone();
            tokio::spawn(async move {
                let mut buf = vec![0u8; 4096];
                let _ = socket.read(&mut buf).await;
                let i = counter
                    .fetch_add(1, Ordering::SeqCst)
                    .min(responses.len().saturating_sub(1));
                let (status, body) = &responses[i];
                let resp = format!(
                    "HTTP/1.1 {} STATUS\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                    status,
                    body.len(),
                    body
                );
                let _ = socket.write_all(resp.as_bytes()).await;
                let _ = socket.shutdown().await;
            });
        }
    });
    (url, handle)
}

/// 启动 serve + 发一个 JSON-RPC 请求 + 收响应
async fn run_rpc(
    spec: Arc<ApiSpec>,
    workflows: BTreeMap<String, Arc<Workflow>>,
    request: &str,
) -> Vec<String> {
    let caller = HttpCaller::new(Session::empty()).expect("caller");
    serve_then(spec, workflows, request, caller).await
}

/// 自定义 caller（用于测试 auth header 注入）
async fn serve_then(
    spec: Arc<ApiSpec>,
    workflows: BTreeMap<String, Arc<Workflow>>,
    request: &str,
    caller: HttpCaller,
) -> Vec<String> {
    let (mut client_write, server_read) = duplex(4096);
    let (server_write, mut client_read) = duplex(4096);

    let base_url = spec.base_url.clone();

    let serve_task = tokio::spawn(async move {
        serve(server_read, server_write, spec, workflows, base_url, caller).await;
    });

    client_write.write_all(request.as_bytes()).await.unwrap();
    client_write.write_all(b"\n").await.unwrap();
    drop(client_write);

    let mut buf = Vec::new();
    use tokio::io::AsyncReadExt;
    let _ = tokio::time::timeout(
        std::time::Duration::from_secs(10),
        client_read.read_to_end(&mut buf),
    )
    .await
    .expect("response timed out (10s)");
    serve_task.await.unwrap();

    let s = String::from_utf8(buf).expect("utf8");
    s.lines()
        .filter(|l| !l.is_empty())
        .map(|s| s.to_string())
        .collect()
}

#[tokio::test]
async fn workflow_run_two_steps_chains_response_body() {
    // 用本地 echo server（无网络依赖）
    let (base, _handle) = spawn_echo_server().await;
    let wf = workflow(
        r#"
name: chain-demo
description: 验证 step 之间 InputRef 解析
steps:
  - name: step1
    endpoint: echo__get__anything_path
    inputs:
      path_params:
        path: "from-step1"
  - name: step2
    endpoint: echo__get__anything_path
    inputs:
      path_params:
        path: "$steps.step1.response.body.url"
"#,
    );
    let mut wfs = BTreeMap::new();
    wfs.insert(wf.name.clone(), wf.clone());

    let req = format!(
        r#"{{"jsonrpc":"2.0","id":1,"method":"workflow.run","params":{{"workflow":{:?},"inputs":{{}}}}}}"#,
        wf.name
    );
    let resp = run_rpc(spec_with_base(&base), wfs, &req).await;
    assert_eq!(resp.len(), 1, "expected 1 response, got: {resp:?}");

    let v: serde_json::Value = serde_json::from_str(&resp[0]).expect("parse resp");
    let result = v.get("result").expect("result field");
    assert_eq!(result.get("status").and_then(|s| s.as_str()), Some("ok"));
    let steps = result
        .get("steps")
        .and_then(|s| s.as_array())
        .expect("steps");
    assert_eq!(steps.len(), 2);
    assert_eq!(steps[0].get("status").and_then(|s| s.as_u64()), Some(200));
    assert_eq!(steps[1].get("status").and_then(|s| s.as_u64()), Some(200));
    let step2_url = steps[1]
        .get("body")
        .and_then(|b| b.get("url"))
        .and_then(|u| u.as_str())
        .expect("step2.body.url");
    assert!(
        step2_url.contains("from-step1"),
        "step2.url should contain 'from-step1' (chained from step1's path), got: {step2_url}"
    );
    let outputs = result.get("outputs").expect("outputs");
    assert!(outputs.get("url").is_some());
}

#[tokio::test]
async fn workflow_run_uses_external_input() {
    let (base, _handle) = spawn_echo_server().await;
    let wf = workflow(
        r#"
name: input-demo
steps:
  - name: only
    endpoint: echo__get__anything_path
    inputs:
      path_params:
        path: "$input.target"
"#,
    );
    let mut wfs = BTreeMap::new();
    wfs.insert(wf.name.clone(), wf.clone());

    let req = format!(
        r#"{{"jsonrpc":"2.0","id":1,"method":"workflow.run","params":{{"workflow":{:?},"inputs":{{"target":"hello-world"}}}}}}"#,
        wf.name
    );
    let resp = run_rpc(spec_with_base(&base), wfs, &req).await;
    assert_eq!(resp.len(), 1);
    let v: serde_json::Value = serde_json::from_str(&resp[0]).expect("parse");
    let result = v.get("result").expect("result");
    let outputs = result.get("outputs").expect("outputs");
    let url = outputs.get("url").and_then(|u| u.as_str()).expect("url");
    assert!(
        url.contains("hello-world"),
        "url should contain 'hello-world' from $input.target, got: {url}"
    );
}

#[tokio::test]
async fn workflow_run_unknown_workflow_returns_error() {
    let (base, _handle) = spawn_echo_server().await;
    let req = r#"{"jsonrpc":"2.0","id":1,"method":"workflow.run","params":{"workflow":"nonexistent","inputs":{}}}"#;
    let resp = run_rpc(spec_with_base(&base), BTreeMap::new(), req).await;
    assert_eq!(resp.len(), 1);
    assert!(
        resp[0].contains("\"code\":-32010"),
        "expected WORKFLOW_NOT_FOUND (-32010), got: {}",
        resp[0]
    );
    assert!(resp[0].contains("nonexistent"));
}

#[tokio::test]
async fn workflow_run_missing_external_input_returns_error() {
    let (base, _handle) = spawn_echo_server().await;
    let wf = workflow(
        r#"
name: needs-input
steps:
  - name: only
    endpoint: echo__get__anything_path
    inputs:
      path_params:
        path: "$input.required_field"
"#,
    );
    let mut wfs = BTreeMap::new();
    wfs.insert(wf.name.clone(), wf.clone());
    let req = format!(
        r#"{{"jsonrpc":"2.0","id":1,"method":"workflow.run","params":{{"workflow":{:?},"inputs":{{}}}}}}"#,
        wf.name
    );
    let resp = run_rpc(spec_with_base(&base), wfs, &req).await;
    assert_eq!(resp.len(), 1);
    assert!(
        resp[0].contains("\"code\":-32012"),
        "expected WORKFLOW_INPUT_INVALID (-32012), got: {}",
        resp[0]
    );
    assert!(resp[0].contains("required_field"));
}

// ─────────────── F 阶段：DAG 拓扑执行 ───────────────

#[tokio::test]
async fn workflow_runs_in_topological_order_when_depends_on_specified() {
    // 数组顺序：read → create（"违反" 依赖）
    // depends_on：create → read
    // 拓扑序应该是 create → read
    let (base, _handle) = spawn_echo_server().await;
    let wf = workflow(
        r#"
name: topo-demo
steps:
  - name: read
    endpoint: echo__get__anything_path
    inputs:
      path_params:
        path: "second"
    depends_on: [create]
  - name: create
    endpoint: echo__get__anything_path
    inputs:
      path_params:
        path: "first"
"#,
    );
    let mut wfs = BTreeMap::new();
    wfs.insert(wf.name.clone(), wf.clone());

    let req = format!(
        r#"{{"jsonrpc":"2.0","id":1,"method":"workflow.run","params":{{"workflow":{:?},"inputs":{{}}}}}}"#,
        wf.name
    );
    let resp = run_rpc(spec_with_base(&base), wfs, &req).await;
    let v: serde_json::Value = serde_json::from_str(&resp[0]).expect("parse");
    let result = v.get("result").expect("result");
    let steps = result
        .get("steps")
        .and_then(|s| s.as_array())
        .expect("steps");

    // 拓扑序：create (无依赖) 先，read 后
    assert_eq!(
        steps[0].get("name").and_then(|n| n.as_str()),
        Some("create")
    );
    assert_eq!(steps[1].get("name").and_then(|n| n.as_str()), Some("read"));

    // 第一个 step 的 url 含 "first"
    let first_url = steps[0]
        .get("body")
        .and_then(|b| b.get("url"))
        .and_then(|u| u.as_str())
        .expect("url");
    assert!(
        first_url.contains("first"),
        "first step should be `create` (path=first), got: {first_url}"
    );
}

#[tokio::test]
async fn workflow_runs_in_array_order_when_no_depends_on() {
    // 没有 depends_on → 数组顺序（向后兼容）
    let (base, _handle) = spawn_echo_server().await;
    let wf = workflow(
        r#"
name: array-order
steps:
  - name: first
    endpoint: echo__get__anything_path
    inputs:
      path_params:
        path: "1"
  - name: second
    endpoint: echo__get__anything_path
    inputs:
      path_params:
        path: "2"
"#,
    );
    let mut wfs = BTreeMap::new();
    wfs.insert(wf.name.clone(), wf.clone());
    let req = format!(
        r#"{{"jsonrpc":"2.0","id":1,"method":"workflow.run","params":{{"workflow":{:?},"inputs":{{}}}}}}"#,
        wf.name
    );
    let resp = run_rpc(spec_with_base(&base), wfs, &req).await;
    let v: serde_json::Value = serde_json::from_str(&resp[0]).expect("parse");
    let result = v.get("result").expect("result");
    let steps = result
        .get("steps")
        .and_then(|s| s.as_array())
        .expect("steps");
    assert_eq!(steps[0].get("name").and_then(|n| n.as_str()), Some("first"));
    assert_eq!(
        steps[1].get("name").and_then(|n| n.as_str()),
        Some("second")
    );
}

// ─────────────── H 阶段：认证 header 注入 ───────────────

#[tokio::test]
async fn auth_bearer_token_is_injected_in_http_requests() {
    // spawn_auth_server：要求 Authorization: Bearer expected-token，否则 401
    // body 包含回显的 auth header 值
    let listener = TcpListener::bind("127.0.0.1:0").await.expect("bind");
    let addr: SocketAddr = listener.local_addr().expect("local_addr");
    let url = format!("http://{}", addr);
    let expected = "expected-token-xyz";

    let expected_clone = expected.to_string();
    let _handle = tokio::spawn(async move {
        loop {
            let (mut socket, _) = match listener.accept().await {
                Ok(p) => p,
                Err(_) => break,
            };
            let expected = expected_clone.clone();
            tokio::spawn(async move {
                let mut buf = vec![0u8; 4096];
                let n = match socket.read(&mut buf).await {
                    Ok(n) => n,
                    Err(_) => return,
                };
                let req = String::from_utf8_lossy(&buf[..n]);
                let auth_line = req
                    .lines()
                    .find(|l| l.to_lowercase().starts_with("authorization:"))
                    .unwrap_or("");
                let status = if auth_line.contains(&expected) {
                    "200"
                } else {
                    "401"
                };
                let body = format!(
                    r#"{{"received_auth":"{}"}}"#,
                    auth_line
                        .replace("Authorization: ", "")
                        .replace("authorization: ", "")
                );
                let resp = format!(
                    "HTTP/1.1 {} OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                    status,
                    body.len(),
                    body
                );
                let _ = socket.write_all(resp.as_bytes()).await;
                let _ = socket.shutdown().await;
            });
        }
    });

    let wf = workflow(
        r#"
name: auth-test
steps:
  - name: call
    endpoint: echo__get__anything_path
"#,
    );
    let mut wfs = BTreeMap::new();
    wfs.insert(wf.name.clone(), wf.clone());

    let req = format!(
        r#"{{"jsonrpc":"2.0","id":1,"method":"workflow.run","params":{{"workflow":{:?},"inputs":{{}}}}}}"#,
        wf.name
    );

    // 1. 没 token：期待 401（executor 视 4xx 为 step failed，返回 error）
    let auth = Session::from_cli_flags(&[], &[]).expect("build");
    let caller = HttpCaller::new(auth).expect("caller");
    let resp = serve_then(spec_with_base(&url), wfs.clone(), &req, caller).await;
    let v: serde_json::Value = serde_json::from_str(&resp[0]).expect("parse");
    let error = v
        .get("error")
        .expect("401 without token should produce error");
    let code = error.get("code").and_then(|c| c.as_i64()).expect("code");
    assert_eq!(code, -32011, "should be WORKFLOW_STEP_FAILED");
    let data_status = error
        .get("data")
        .and_then(|d| d.get("status"))
        .and_then(|s| s.as_u64())
        .expect("data.status");
    assert_eq!(data_status, 401, "server reported 401");

    // 2. 有正确 token：期待 200
    let auth = Session::from_cli_flags(&[expected.to_string()], &[]).expect("build");
    let caller = HttpCaller::new(auth).expect("caller");
    let resp = serve_then(spec_with_base(&url), wfs, &req, caller).await;
    let v: serde_json::Value = serde_json::from_str(&resp[0]).expect("parse");
    let steps = v
        .get("result")
        .and_then(|r| r.get("steps"))
        .and_then(|s| s.as_array())
        .expect("steps");
    let first_status = steps[0]
        .get("status")
        .and_then(|s| s.as_u64())
        .expect("status");
    assert_eq!(first_status, 200, "with bearer should get 200");
    // body 里有 auth 回显
    let body = steps[0]
        .get("body")
        .and_then(|b| b.get("received_auth"))
        .and_then(|s| s.as_str())
        .expect("body.received_auth");
    assert!(
        body.contains(expected),
        "body should echo auth header: {body}"
    );
}

#[tokio::test]
async fn wrong_bearer_token_returns_401() {
    let listener = TcpListener::bind("127.0.0.1:0").await.expect("bind");
    let addr: SocketAddr = listener.local_addr().expect("local_addr");
    let url = format!("http://{}", addr);
    let _handle = tokio::spawn(async move {
        loop {
            let (mut socket, _) = match listener.accept().await {
                Ok(p) => p,
                Err(_) => break,
            };
            tokio::spawn(async move {
                let mut buf = vec![0u8; 4096];
                let _ = socket.read(&mut buf).await;
                let body = r#"{"ok":true}"#;
                let resp = format!(
                    "HTTP/1.1 401 Unauthorized\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                    body.len(), body
                );
                let _ = socket.write_all(resp.as_bytes()).await;
                let _ = socket.shutdown().await;
            });
        }
    });

    let wf = workflow(
        r#"
name: auth-test
steps:
  - name: call
    endpoint: echo__get__anything_path
"#,
    );
    let mut wfs = BTreeMap::new();
    wfs.insert(wf.name.clone(), wf.clone());

    let req = format!(
        r#"{{"jsonrpc":"2.0","id":1,"method":"workflow.run","params":{{"workflow":{:?},"inputs":{{}}}}}}"#,
        wf.name
    );

    let auth = Session::from_cli_flags(&["wrong-token".to_string()], &[]).expect("build");
    let caller = HttpCaller::new(auth).expect("caller");
    let resp = serve_then(spec_with_base(&url), wfs, &req, caller).await;
    let v: serde_json::Value = serde_json::from_str(&resp[0]).expect("parse");
    // 4xx 视作 step 失败
    assert!(
        v.get("error").is_some(),
        "wrong token should produce error response"
    );
    let code = v
        .get("error")
        .and_then(|e| e.get("code"))
        .and_then(|c| c.as_i64())
        .expect("error code");
    assert_eq!(code, -32011, "should be WORKFLOW_STEP_FAILED");
}

#[tokio::test]
async fn custom_header_is_sent() {
    // 验证 --auth-header "X-API-Key=xxx" 也注入
    let listener = TcpListener::bind("127.0.0.1:0").await.expect("bind");
    let addr: SocketAddr = listener.local_addr().expect("local_addr");
    let url = format!("http://{}", addr);
    let api_key = "secret-key-123";
    let expected_header = format!("X-API-Key: {api_key}");
    let expected_clone = expected_header.clone();
    let _handle = tokio::spawn(async move {
        loop {
            let (mut socket, _) = match listener.accept().await {
                Ok(p) => p,
                Err(_) => break,
            };
            let expected = expected_clone.clone();
            tokio::spawn(async move {
                let mut buf = vec![0u8; 4096];
                let n = socket.read(&mut buf).await.unwrap_or(0);
                let req = String::from_utf8_lossy(&buf[..n]);
                // HTTP header name case-insensitive: lowercase compare
                let req_lower = req.to_lowercase();
                let expected_lower = expected.to_lowercase();
                let body = if req_lower.contains(&expected_lower) {
                    r#"{"ok":true}"#
                } else {
                    r#"{"error":"missing key"}"#
                };
                let resp = format!(
                    "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                    body.len(),
                    body
                );
                let _ = socket.write_all(resp.as_bytes()).await;
                let _ = socket.shutdown().await;
            });
        }
    });

    let wf = workflow(
        r#"
name: custom-header-test
steps:
  - name: call
    endpoint: echo__get__anything_path
"#,
    );
    let mut wfs = BTreeMap::new();
    wfs.insert(wf.name.clone(), wf.clone());

    let req = format!(
        r#"{{"jsonrpc":"2.0","id":1,"method":"workflow.run","params":{{"workflow":{:?},"inputs":{{}}}}}}"#,
        wf.name
    );

    let auth = Session::from_cli_flags(
        &[],
        &[format!("X-API-Key={api_key}"), "X-Tenant=acme".to_string()],
    )
    .expect("build");
    let caller = HttpCaller::new(auth).expect("caller");
    let resp = serve_then(spec_with_base(&url), wfs, &req, caller).await;
    let v: serde_json::Value = serde_json::from_str(&resp[0]).expect("parse");
    let steps = v
        .get("result")
        .and_then(|r| r.get("steps"))
        .and_then(|s| s.as_array())
        .expect("steps");
    // body 是 server 回的 {"ok":true}
    let body = &steps[0].get("body");
    assert_eq!(
        body.and_then(|b| b.get("ok")).and_then(|o| o.as_bool()),
        Some(true),
        "custom header X-API-Key should be sent: {body:?}"
    );
}

// ─────────────────────── 进程步骤（kind: exec）───────────────────────
//
// 全部用系统自带的 echo / exit 构造，跨平台可跑，不依赖任何示例业务场景。

#[cfg(windows)]
fn echo_args(parts: &[&str]) -> Vec<String> {
    let mut v = vec!["cmd".to_string(), "/C".to_string(), "echo".to_string()];
    v.extend(parts.iter().map(|s| s.to_string()));
    v
}

#[cfg(not(windows))]
fn echo_args(parts: &[&str]) -> Vec<String> {
    let mut v = vec!["echo".to_string()];
    v.extend(parts.iter().map(|s| s.to_string()));
    v
}

#[cfg(windows)]
fn fail_args(code: i32) -> Vec<String> {
    vec!["cmd".to_string(), "/C".to_string(), format!("exit {code}")]
}

#[cfg(not(windows))]
fn fail_args(code: i32) -> Vec<String> {
    vec!["sh".to_string(), "-c".to_string(), format!("exit {code}")]
}

/// 把参数数组渲染成 YAML 流式序列，例如 `["echo", "hi"]`
fn yaml_seq(parts: &[String]) -> String {
    let items: Vec<String> = parts.iter().map(|p| format!("{p:?}")).collect();
    format!("[{}]", items.join(", "))
}

fn exec_workflow(name: &str, steps_yaml: &str) -> BTreeMap<String, Arc<Workflow>> {
    let yaml = format!("name: {name}\nsteps:\n{steps_yaml}");
    let wf = workflow(&yaml);
    let mut m = BTreeMap::new();
    m.insert(name.to_string(), wf);
    m
}

fn run_req(name: &str) -> String {
    format!(
        r#"{{"jsonrpc":"2.0","id":1,"method":"workflow.run","params":{{"workflow":"{name}","inputs":{{}}}}}}"#
    )
}

#[tokio::test]
async fn workflow_outputs_projection_replaces_last_step_body() {
    // 显式 outputs：返回的是投影出来的对象，而不是"最后一步 body"
    let (base, _handle) = spawn_local_server(r#"{"id":"abc","name":"fluffy"}"#.to_string()).await;

    let yaml = r#"
name: projected
steps:
  - name: h1
    endpoint: echo__get__anything_path
    inputs:
      path_params:
        path: "demo"
outputs:
  the_id: "$steps.h1.response.body.id"
  static_note: "done"
"#;
    let wf = workflow(yaml);
    let mut wfs = BTreeMap::new();
    wfs.insert(wf.name.clone(), wf.clone());

    let req = format!(
        r#"{{"jsonrpc":"2.0","id":1,"method":"workflow.run","params":{{"workflow":{:?},"inputs":{{}}}}}}"#,
        wf.name
    );
    let resp = run_rpc(spec_with_base(&base), wfs, &req).await;
    let v: serde_json::Value = serde_json::from_str(&resp[0]).expect("parse resp");

    let outputs = v["result"]["outputs"]
        .as_object()
        .unwrap_or_else(|| panic!("outputs 应是对象: {v}"));
    assert_eq!(outputs.get("the_id").and_then(|x| x.as_str()), Some("abc"));
    assert_eq!(
        outputs.get("static_note").and_then(|x| x.as_str()),
        Some("done")
    );
    assert_eq!(outputs.len(), 2, "只应包含投影字段: {v}");
}

#[tokio::test]
async fn exec_step_captures_stdout_and_exit_code() {
    let steps = format!(
        "  - name: e1\n    command: {}\n",
        yaml_seq(&echo_args(&["hello"]))
    );
    let wfs = exec_workflow("exec-basic", &steps);
    let spec = spec_with_base("http://127.0.0.1:1");

    let lines = run_rpc(spec, wfs, &run_req("exec-basic")).await;
    let v: serde_json::Value = serde_json::from_str(&lines[0]).expect("json");

    let step = &v["result"]["steps"][0];
    assert_eq!(step["kind"], "exec", "step: {step}");
    assert_eq!(step["exit_code"], 0, "step: {step}");
    assert!(
        step["stdout"].as_str().unwrap_or("").contains("hello"),
        "stdout should contain echo output: {step}"
    );
    assert_eq!(step["failed"], false, "step: {step}");
}

#[tokio::test]
async fn exec_step_output_is_referencable_by_next_step() {
    // e2 的参数里引用 e1 的 stdout，是"多步聚合"最基本的数据流
    let steps = format!(
        "  - name: e1\n    command: {}\n  - name: e2\n    depends_on: [e1]\n    command: {}\n",
        yaml_seq(&echo_args(&["hello"])),
        yaml_seq(&echo_args(&["$steps.e1.exec.stdout"])),
    );
    let wfs = exec_workflow("exec-chain", &steps);
    let spec = spec_with_base("http://127.0.0.1:1");

    let lines = run_rpc(spec, wfs, &run_req("exec-chain")).await;
    let v: serde_json::Value = serde_json::from_str(&lines[0]).expect("json");

    let steps = v["result"]["steps"].as_array().expect("steps");
    assert_eq!(steps.len(), 2, "两个步骤都应执行: {v}");
    assert!(
        steps[1]["stdout"].as_str().unwrap_or("").contains("hello"),
        "第二步应当拿到第一步的 stdout: {}",
        steps[1]
    );
}

#[tokio::test]
async fn http_and_exec_steps_can_be_mixed_in_one_workflow() {
    // "原子能力"的核心用例：一个 workflow 里既有 HTTP 调用又有本地进程，
    // 进程步骤引用 HTTP 响应里的 JSON 字段。
    let (base, _handle) = spawn_local_server(r#"{"a":1}"#.to_string()).await;

    let yaml = format!(
        r#"
name: mixed-capability
steps:
  - name: h1
    endpoint: echo__get__anything_path
    inputs:
      path_params:
        path: "demo"
  - name: e2
    command: {}
"#,
        yaml_seq(&echo_args(&["$steps.h1.response.body.a"])),
    );

    let wf = workflow(&yaml);
    let mut wfs = BTreeMap::new();
    wfs.insert(wf.name.clone(), wf.clone());

    let req = format!(
        r#"{{"jsonrpc":"2.0","id":1,"method":"workflow.run","params":{{"workflow":{:?},"inputs":{{}}}}}}"#,
        wf.name
    );
    let resp = run_rpc(spec_with_base(&base), wfs, &req).await;
    let v: serde_json::Value = serde_json::from_str(&resp[0]).expect("parse resp");

    let steps = v["result"]["steps"]
        .as_array()
        .unwrap_or_else(|| panic!("响应里没有 steps: {v}"));
    assert_eq!(steps.len(), 2, "应执行 HTTP + 进程两步: {v}");
    assert_eq!(steps[0]["kind"], "http", "{v}");
    assert_eq!(steps[1]["kind"], "exec", "{v}");
    assert_eq!(steps[0]["body"]["a"], 1, "HTTP 步骤应带回 JSON: {v}");
    assert!(
        steps[1]["stdout"].as_str().unwrap_or("").contains('1'),
        "进程步骤应引用到 HTTP 响应里的 a: {}",
        steps[1]
    );
}

#[tokio::test]
async fn exec_step_failure_returns_step_failed_with_partial_steps() {
    let steps = format!("  - name: e1\n    command: {}\n", yaml_seq(&fail_args(3)));
    let wfs = exec_workflow("exec-fail", &steps);
    let spec = spec_with_base("http://127.0.0.1:1");

    let lines = run_rpc(spec, wfs, &run_req("exec-fail")).await;
    let v: serde_json::Value = serde_json::from_str(&lines[0]).expect("json");

    assert_eq!(
        v["error"]["code"], -32011,
        "非零退出码应报 workflow step failed: {v}"
    );
    // 失败也要带回已完成步骤，agent 才能判断走到哪一步
    let steps = v["error"]["data"]["steps"]
        .as_array()
        .expect("error.data.steps");
    assert_eq!(steps.len(), 1, "应保留失败步骤: {v}");
    assert_eq!(steps[0]["exit_code"], 3, "应记录真实退出码: {v}");
}

#[tokio::test]
async fn exec_step_allow_failure_continues_and_keeps_failure_record() {
    let steps = format!(
        "  - name: e1\n    allow_failure: true\n    command: {}\n  - name: e2\n    depends_on: [e1]\n    command: {}\n",
        yaml_seq(&fail_args(3)),
        yaml_seq(&echo_args(&["done"])),
    );
    let wfs = exec_workflow("exec-allow-failure", &steps);
    let spec = spec_with_base("http://127.0.0.1:1");

    let lines = run_rpc(spec, wfs, &run_req("exec-allow-failure")).await;
    let v: serde_json::Value = serde_json::from_str(&lines[0]).expect("json");

    let steps = v["result"]["steps"].as_array().expect("steps");
    assert_eq!(steps.len(), 2, "allow_failure 后应继续执行: {v}");
    assert_eq!(steps[0]["failed"], true, "失败记录必须保留: {v}");
    assert_eq!(steps[0]["exit_code"], 3, "应保留退出码: {v}");
    assert_eq!(steps[1]["failed"], false, "后续步骤应正常执行: {v}");
}

#[tokio::test]
async fn array_index_out_of_range_fails_with_clear_message() {
    // 数组下标支持的正向用例在二进制级 E2E 里；这里锁住越界时的行为
    let (base, _handle) = spawn_local_server(r#"[{"id":1}]"#.to_string()).await;

    let yaml = r#"
name: idx-oob
steps:
  - name: h1
    endpoint: echo__get__anything_path
    inputs:
      path_params:
        path: "demo"
  - name: h2
    endpoint: echo__get__anything_path
    inputs:
      path_params:
        path: "$steps.h1.response.body.5.id"
"#;
    let wf = workflow(yaml);
    let mut wfs = BTreeMap::new();
    wfs.insert(wf.name.clone(), wf.clone());
    let req = format!(
        r#"{{"jsonrpc":"2.0","id":1,"method":"workflow.run","params":{{"workflow":{:?},"inputs":{{}}}}}}"#,
        wf.name
    );
    let resp = run_rpc(spec_with_base(&base), wfs, &req).await;
    let v: serde_json::Value = serde_json::from_str(&resp[0]).expect("parse resp");

    assert_eq!(v["error"]["code"], -32012, "越界应报输入非法: {v}");
    let msg = v["error"]["message"].as_str().unwrap_or("");
    assert!(
        msg.contains("response.body.5.id") || msg.contains("not found"),
        "错误信息应指出取不到的路径: {v}"
    );
}

// ─────────────────── 同层执行顺序（回归）───────────────────

#[tokio::test]
async fn same_layer_steps_follow_array_order() {
    // 回归：execution_order 曾排完序却从尾部 pop，导致同层步骤按数组倒序执行
    let yaml = format!(
        r#"
name: order-demo
steps:
  - name: first
    command: {}
  - name: second
    command: {}
  - name: last
    depends_on: [first, second]
    command: {}
"#,
        yaml_seq(&echo_args(&["one"])),
        yaml_seq(&echo_args(&["two"])),
        yaml_seq(&echo_args(&["three"])),
    );

    let wf = workflow(&yaml);
    let mut wfs = BTreeMap::new();
    wfs.insert(wf.name.clone(), wf.clone());
    let req = format!(
        r#"{{"jsonrpc":"2.0","id":1,"method":"workflow.run","params":{{"workflow":{:?},"inputs":{{}}}}}}"#,
        wf.name
    );
    let resp = run_rpc(spec_with_base("http://127.0.0.1:1"), wfs, &req).await;
    let v: serde_json::Value = serde_json::from_str(&resp[0]).expect("parse resp");

    let steps = v["result"]["steps"]
        .as_array()
        .unwrap_or_else(|| panic!("响应里没有 steps: {v}"));
    assert_eq!(steps[0]["name"], "first", "同层应按数组顺序: {v}");
    assert_eq!(steps[1]["name"], "second", "同层应按数组顺序: {v}");
    assert_eq!(steps[2]["name"], "last", "有依赖的应在最后: {v}");
}

// ───────────────────── 嵌套 workflow ─────────────────────

const CHILD_WF: &str = r#"
name: child-wf
inputs:
  - name: msg
    type: string
steps:
  - name: say
    command: ["echo", "$input.msg"]
outputs:
  spoken: "$steps.say.exec.stdout"
"#;

#[tokio::test]
async fn nested_workflow_runs_and_exposes_child_outputs() {
    let parent = workflow(
        r#"
name: parent-wf
steps:
  - name: call
    workflow: child-wf
    with:
      msg: "hi"
outputs:
  got: "$steps.call.workflow.outputs.spoken"
"#,
    );

    let mut wfs = BTreeMap::new();
    let child = workflow(CHILD_WF);
    wfs.insert(child.name.clone(), child);
    wfs.insert(parent.name.clone(), parent.clone());

    let req = format!(
        r#"{{"jsonrpc":"2.0","id":1,"method":"workflow.run","params":{{"workflow":{:?},"inputs":{{}}}}}}"#,
        parent.name
    );
    let resp = run_rpc(spec_with_base("http://127.0.0.1:1"), wfs, &req).await;
    let v: serde_json::Value = serde_json::from_str(&resp[0]).expect("parse resp");

    let steps = v["result"]["steps"]
        .as_array()
        .unwrap_or_else(|| panic!("响应里没有 steps: {v}"));
    assert_eq!(steps[0]["kind"], "workflow", "应是嵌套步骤: {v}");
    assert!(
        steps[0]["nested"].as_array().is_some(),
        "应带回子 workflow 的步骤明细: {}",
        steps[0]
    );
    // 父层投影能读到子层的 outputs
    let got = v["result"]["outputs"]["got"]
        .as_str()
        .unwrap_or_else(|| panic!("outputs.got 缺失: {v}"));
    assert!(got.contains("hi"), "应拿到子 workflow 的输出: {got}");
}

#[tokio::test]
async fn nested_workflow_failure_surfaces_child_steps() {
    // 子 workflow 引用不存在的 endpoint → 运行时失败
    let child = workflow(
        r#"
name: broken-child
steps:
  - name: bad
    endpoint: ghost__get__nope
"#,
    );
    let parent = workflow(
        r#"
name: parent-broken
steps:
  - name: call
    workflow: broken-child
"#,
    );

    let mut wfs = BTreeMap::new();
    wfs.insert(child.name.clone(), child);
    wfs.insert(parent.name.clone(), parent.clone());

    let req = format!(
        r#"{{"jsonrpc":"2.0","id":1,"method":"workflow.run","params":{{"workflow":{:?},"inputs":{{}}}}}}"#,
        parent.name
    );
    let resp = run_rpc(spec_with_base("http://127.0.0.1:1"), wfs, &req).await;
    let v: serde_json::Value = serde_json::from_str(&resp[0]).expect("parse resp");

    let err = v.get("error").unwrap_or_else(|| panic!("应当失败: {v}"));
    assert!(
        err["message"]
            .as_str()
            .unwrap_or("")
            .contains("子 workflow"),
        "错误信息应指明是子 workflow 失败: {v}"
    );
    let steps = err["data"]["steps"]
        .as_array()
        .unwrap_or_else(|| panic!("应带回父层步骤: {v}"));
    assert!(
        steps[0]["nested"].as_array().is_some(),
        "父层失败步骤里应能看到子层明细: {v}"
    );
}

// ─────────────────────── 条件执行（when）───────────────────────

#[tokio::test]
async fn when_false_skips_step_and_propagates_to_dependents() {
    let (base, _handle) = spawn_local_server(r#"{"a":1}"#.to_string()).await;

    let yaml = format!(
        r#"
name: skip-demo
steps:
  - name: h1
    endpoint: echo__get__anything_path
    inputs:
      path_params:
        path: "demo"
  - name: skipped
    when: "$steps.h1.response.body.a == 999"
    command: {}
  - name: downstream
    depends_on: [skipped]
    command: {}
"#,
        yaml_seq(&echo_args(&["should-not-run"])),
        yaml_seq(&echo_args(&["should-not-run-either"])),
    );

    let wf = workflow(&yaml);
    let mut wfs = BTreeMap::new();
    wfs.insert(wf.name.clone(), wf.clone());
    let req = format!(
        r#"{{"jsonrpc":"2.0","id":1,"method":"workflow.run","params":{{"workflow":{:?},"inputs":{{}}}}}}"#,
        wf.name
    );
    let resp = run_rpc(spec_with_base(&base), wfs, &req).await;
    let v: serde_json::Value = serde_json::from_str(&resp[0]).expect("parse resp");

    let steps = v["result"]["steps"]
        .as_array()
        .unwrap_or_else(|| panic!("响应里没有 steps: {v}"));
    assert_eq!(steps.len(), 3, "跳过的步骤也要出现在结果里: {v}");
    assert_eq!(steps[1]["skipped"], true, "when 为假应跳过: {v}");
    assert_eq!(steps[2]["skipped"], true, "依赖被跳过的步骤应传递跳过: {v}");
    assert_eq!(steps[1]["stdout"], serde_json::Value::Null, "{v}");
    // 跳过的步骤不算失败
    assert_eq!(steps[1]["failed"], false, "{v}");
}

#[tokio::test]
async fn when_true_runs_step() {
    let (base, _handle) = spawn_local_server(r#"{"a":1}"#.to_string()).await;

    let yaml = format!(
        r#"
name: when-true
steps:
  - name: h1
    endpoint: echo__get__anything_path
    inputs:
      path_params:
        path: "demo"
  - name: ran
    when: "$steps.h1.response.body.a == 1"
    command: {}
"#,
        yaml_seq(&echo_args(&["ran"])),
    );

    let wf = workflow(&yaml);
    let mut wfs = BTreeMap::new();
    wfs.insert(wf.name.clone(), wf.clone());
    let req = format!(
        r#"{{"jsonrpc":"2.0","id":1,"method":"workflow.run","params":{{"workflow":{:?},"inputs":{{}}}}}}"#,
        wf.name
    );
    let resp = run_rpc(spec_with_base(&base), wfs, &req).await;
    let v: serde_json::Value = serde_json::from_str(&resp[0]).expect("parse resp");

    let steps = v["result"]["steps"].as_array().expect("steps");
    assert_eq!(steps[1]["skipped"], false, "条件为真应执行: {v}");
    assert!(
        steps[1]["stdout"].as_str().unwrap_or("").contains("ran"),
        "应真的执行了命令: {}",
        steps[1]
    );
}

// ─────────────────────── 重试（retry）───────────────────────

const ONE_STEP_WITH_RETRY: &str = r#"
name: retry-demo
steps:
  - name: h1
    endpoint: echo__get__anything_path
    inputs:
      path_params:
        path: "demo"
    retry:
      attempts: 3
      backoff_ms: 0
"#;

#[tokio::test]
async fn retry_succeeds_after_transient_5xx() {
    let (base, _handle) = spawn_sequence_server(vec![
        (500, r#"{"err":"boom"}"#.to_string()),
        (200, r#"{"ok":true}"#.to_string()),
    ])
    .await;

    let wf = workflow(ONE_STEP_WITH_RETRY);
    let mut wfs = BTreeMap::new();
    wfs.insert(wf.name.clone(), wf.clone());
    let req = format!(
        r#"{{"jsonrpc":"2.0","id":1,"method":"workflow.run","params":{{"workflow":{:?},"inputs":{{}}}}}}"#,
        wf.name
    );
    let resp = run_rpc(spec_with_base(&base), wfs, &req).await;
    let v: serde_json::Value = serde_json::from_str(&resp[0]).expect("parse resp");

    let steps = v["result"]["steps"]
        .as_array()
        .unwrap_or_else(|| panic!("应重试后成功: {v}"));
    assert_eq!(steps[0]["status"], 200, "第二次应成功: {v}");
    assert_eq!(steps[0]["attempts"], 2, "应记录实际尝试次数: {v}");
    assert_eq!(steps[0]["failed"], false, "{v}");
}

#[tokio::test]
async fn retry_does_not_retry_client_error_4xx() {
    let (base, _handle) = spawn_sequence_server(vec![(400, r#"{"err":"bad"}"#.to_string())]).await;

    let wf = workflow(ONE_STEP_WITH_RETRY);
    let mut wfs = BTreeMap::new();
    wfs.insert(wf.name.clone(), wf.clone());
    let req = format!(
        r#"{{"jsonrpc":"2.0","id":1,"method":"workflow.run","params":{{"workflow":{:?},"inputs":{{}}}}}}"#,
        wf.name
    );
    let resp = run_rpc(spec_with_base(&base), wfs, &req).await;
    let v: serde_json::Value = serde_json::from_str(&resp[0]).expect("parse resp");

    assert_eq!(v["error"]["code"], -32011, "4xx 应整体失败: {v}");
    let steps = v["error"]["data"]["steps"]
        .as_array()
        .expect("error.data.steps");
    assert_eq!(steps[0]["attempts"], 1, "4xx 不应重试: {v}");
}
