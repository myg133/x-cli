//! 二进制级 E2E：真实公开 OpenAPI spec + 本地 mock 后端
//!
//! 用 petstore3 的公开 `openapi.json`（真实存在的公开 spec，已固化进 fixtures），
//! 走完整链路：
//!
//! ```text
//! 公开 spec → x emit（含聚类）→ skill 目录 → x serve --mcp → tools/call
//! ```
//!
//! 覆盖的能力：
//! - HTTP 步骤 + 数组下标引用（`$steps.list.response.body.0.id`）
//! - 进程（exec）步骤引用 HTTP 结果
//! - 显式 outputs 投影
//! - 嵌套 workflow（父调用子）
//!
//! 后端用本地 mock：**0 外部网络**，CI 里可稳定复现。真实公开 API 的联调放在
//! 人工验证里做，不进 CI（会依赖第三方可用性）。

use std::fs;
use std::io::{Read, Write};
use std::net::{TcpListener, TcpStream};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{SystemTime, UNIX_EPOCH};

const BIN: &str = env!("CARGO_BIN_EXE_x");
const SPEC: &str = include_str!("fixtures/petstore3.json");

/// 子 workflow：列表 → 按数组下标取第一条 → 查详情 → exec 记录名字
///
/// `echo` 在 Windows 上是 cmd 内建命令而不是可执行文件，所以命令数组要按平台生成。
const CHILD_WF_TPL: &str = r#"
name: e2e_pet_probe
inputs:
  - name: status
    type: string
    default: "available"
    enum: ["available", "pending", "sold"]
steps:
  - name: list
    endpoint: pet__get__pet_findByStatus
    inputs:
      query:
        status: "$input.status"
  - name: detail
    depends_on: [list]
    endpoint: pet__get__pet_petId
    inputs:
      path_params:
        petId: "$steps.list.response.body.0.id"
  - name: record
    depends_on: [detail]
    command: __RECORD_CMD__
outputs:
  pet_id: "$steps.detail.response.body.id"
  pet_name: "$steps.detail.response.body.name"
  recorded: "$steps.record.exec.stdout"
"#;

#[cfg(windows)]
const RECORD_CMD: &str = r#"["cmd", "/C", "echo", "$steps.detail.response.body.name"]"#;

#[cfg(not(windows))]
const RECORD_CMD: &str = r#"["echo", "$steps.detail.response.body.name"]"#;

fn child_wf() -> String {
    CHILD_WF_TPL.replace("__RECORD_CMD__", RECORD_CMD)
}

/// 父 workflow：嵌套调用子 workflow
const PARENT_WF: &str = r#"
name: e2e_pet_parent
steps:
  - name: child
    workflow: e2e_pet_probe
    with:
      status: "available"
outputs:
  id_from_child: "$steps.child.workflow.outputs.pet_id"
  name_from_child: "$steps.child.workflow.outputs.pet_name"
"#;

struct TempDir {
    path: PathBuf,
}

impl TempDir {
    fn new(tag: &str) -> Self {
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .expect("clock")
            .as_nanos();
        let path = std::env::temp_dir().join(format!("x-cli-e2e-{tag}-{nanos}"));
        fs::create_dir_all(&path).expect("create temp dir");
        Self { path }
    }

    fn write(&self, name: &str, content: &str) -> PathBuf {
        let p = self.path.join(name);
        fs::write(&p, content).expect("write file");
        p
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.path);
    }
}

fn as_str(p: &Path) -> &str {
    p.to_str().expect("utf-8 path")
}

/// 本地 mock：`/pet/findByStatus` 回数组，`/pet/{id}` 回单个对象
fn spawn_mock() -> String {
    let listener = TcpListener::bind("127.0.0.1:0").expect("bind mock");
    let addr = listener.local_addr().expect("addr");

    std::thread::spawn(move || {
        for stream in listener.incoming() {
            let Ok(mut stream) = stream else { break };
            let _ = handle_mock(&mut stream);
        }
    });

    format!("http://{addr}/api/v3")
}

fn handle_mock(stream: &mut TcpStream) -> std::io::Result<()> {
    let mut buf = [0u8; 2048];
    let n = stream.read(&mut buf)?;
    let req = String::from_utf8_lossy(&buf[..n]).to_string();
    let path = req
        .lines()
        .next()
        .and_then(|line| line.split_whitespace().nth(1))
        .unwrap_or("/");

    let body = if path.contains("findByStatus") {
        r#"[{"id":42,"name":"mocked-pet","status":"available"},{"id":43,"name":"second-pet","status":"available"}]"#
            .to_string()
    } else if path.contains("/pet/42") {
        r#"{"id":42,"name":"mocked-pet","status":"available"}"#.to_string()
    } else {
        r#"{"error":"unexpected path"}"#.to_string()
    };

    let resp = format!(
        "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
        body.len(),
        body
    );
    stream.write_all(resp.as_bytes())?;
    stream.flush()
}

/// 跑一次二进制，喂一条 JSON-RPC 请求，返回 (成功与否, stdout, stderr)
fn run_serve(skill: &Path, base_url: &str, request: &str) -> (bool, String, String) {
    let mut child = Command::new(BIN)
        .args([
            "serve",
            "--skill",
            as_str(skill),
            "--mcp",
            // skill 里含进程步骤，必须显式放行——这本身也是被 E2E 覆盖的行为
            "--allow-exec",
            "--base-url",
            base_url,
        ])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("spawn x serve");

    child
        .stdin
        .as_mut()
        .expect("stdin")
        .write_all(format!("{request}\n").as_bytes())
        .expect("write request");
    // 关闭 stdin → serve 退出
    drop(child.stdin.take());

    let out = child.wait_with_output().expect("wait");
    (
        out.status.success(),
        String::from_utf8_lossy(&out.stdout).to_string(),
        String::from_utf8_lossy(&out.stderr).to_string(),
    )
}

#[test]
fn e2e_public_spec_emit_serve_and_call_nested_workflow() {
    let dir = TempDir::new("pipeline");
    let spec = dir.write("petstore3.json", SPEC);
    let child_wf = dir.write("child.yaml", &child_wf());
    let parent_wf = dir.write("parent.yaml", PARENT_WF);
    let skill = dir.path.join("skill");

    // 1) emit：真实公开 spec + 两个 workflow + 聚类草稿
    let emit = Command::new(BIN)
        .args([
            "emit",
            as_str(&spec),
            "--out",
            as_str(&skill),
            "--format",
            "mcp",
            "--workflow",
            as_str(&child_wf),
            "--workflow",
            as_str(&parent_wf),
            "--allow-exec",
            "--cluster",
        ])
        .output()
        .expect("run emit");
    assert!(
        emit.status.success(),
        "emit 应成功；stderr: {}",
        String::from_utf8_lossy(&emit.stderr)
    );

    // 工作流落盘 + 聚类草稿就位
    assert!(skill.join("workflows/e2e_pet_probe.yaml").exists());
    assert!(skill.join("workflows/e2e_pet_parent.yaml").exists());
    assert!(
        skill.join("workflows/_candidates").exists(),
        "真实 spec 上应产出聚类草稿"
    );
    // 草稿不能进 tool 清单
    let tools = fs::read_to_string(skill.join("mcp-tools.json")).expect("tools json");
    assert!(!tools.contains("pet_create_and_read"), "草稿不应成为 tool");

    // 2) serve + 调嵌套 workflow（后端是本地 mock）
    let base = spawn_mock();
    let req = r#"{"jsonrpc":"2.0","id":1,"method":"tools/call","params":{"name":"e2e_pet_parent","arguments":{}}}"#;
    let (ok, stdout, stderr) = run_serve(&skill, &base, req);

    assert!(ok, "serve 应正常退出；stdout: {stdout}\nstderr: {stderr}");
    assert!(
        stdout.contains("\"isError\":false"),
        "调用应成功；stdout: {stdout}"
    );

    // 3) 断言真实数据流：数组下标 → 详情 → exec → 嵌套输出投影
    let json_line = stdout
        .lines()
        .find(|l| l.trim_start().starts_with('{'))
        .expect("应有一行 JSON 响应");
    let v: serde_json::Value = serde_json::from_str(json_line).expect("parse response");

    let text = v["result"]["content"][0]["text"]
        .as_str()
        .expect("content text");
    let payload: serde_json::Value = serde_json::from_str(text).expect("parse payload");

    assert_eq!(
        payload["outputs"]["id_from_child"], 42,
        "应取到列表第一条的 id: {payload}"
    );
    assert_eq!(
        payload["outputs"]["name_from_child"], "mocked-pet",
        "应取到详情里的名字: {payload}"
    );

    let nested = payload["steps"][0]["nested"]
        .as_array()
        .unwrap_or_else(|| panic!("父层应带子层明细: {payload}"));
    assert_eq!(nested.len(), 3, "子 workflow 应执行 3 步: {payload}");
    assert_eq!(nested[2]["kind"], "exec", "第三步应是进程步骤");
    assert!(
        nested[2]["stdout"]
            .as_str()
            .unwrap_or("")
            .contains("mocked-pet"),
        "exec 应拿到 HTTP 结果: {}",
        nested[2]
    );
}

#[test]
fn e2e_serve_refuses_exec_workflow_without_allow_exec() {
    let dir = TempDir::new("gate");
    let spec = dir.write("petstore3.json", SPEC);
    let child_wf = dir.write("child.yaml", &child_wf());
    let skill = dir.path.join("skill");

    let emit = Command::new(BIN)
        .args([
            "emit",
            as_str(&spec),
            "--out",
            as_str(&skill),
            "--format",
            "mcp",
            "--workflow",
            as_str(&child_wf),
            "--allow-exec",
        ])
        .output()
        .expect("run emit");
    assert!(emit.status.success());

    // 不带 --allow-exec 启动：应拒绝
    let out = Command::new(BIN)
        .args(["serve", "--skill", as_str(&skill), "--mcp"])
        .stdin(Stdio::null())
        .output()
        .expect("run serve");
    assert!(!out.status.success(), "含 exec 步骤时应拒绝启动");
    assert!(
        String::from_utf8_lossy(&out.stderr).contains("--allow-exec"),
        "错误信息应指向 --allow-exec"
    );
}
