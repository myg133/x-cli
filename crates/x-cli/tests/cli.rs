//! `x` CLI 的集成测试。
//!
//! 覆盖 4 个子命令的正向与反向路径，并额外守住两类曾经真实漂移过的契约：
//!
//! 1. `--format` 的可选值必须与 README 命令表一致 —— 历史上 README 写过 `md`，
//!    而 clap 只接受 `markdown`，用户照着文档敲会直接报错。
//! 2. 版本号在 `Cargo.toml` / `Cargo.lock` / `package.json` / `AGENTS.md`
//!    四处必须一致 —— 历史上靠手工同步，已经漂过至少两次。
//!
//! 约定（见 AGENTS.md）：全部 0 网络，只做本地文件读写；fixture 用 `include_str!` 内联。

use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};
use std::time::{SystemTime, UNIX_EPOCH};

/// cargo 为集成测试注入的二进制路径（对应 `[[bin]] name = "x"`）
const BIN: &str = env!("CARGO_BIN_EXE_x");

const PETSTORE: &str = include_str!("fixtures/petstore.yaml");
const WORKFLOW_OK: &str = include_str!("fixtures/workflow-ok.yaml");
const WORKFLOW_BAD_ENDPOINT: &str = include_str!("fixtures/workflow-bad-endpoint.yaml");
const WORKFLOW_EXEC: &str = include_str!("fixtures/workflow-exec.yaml");

/// 临时目录，离开作用域时自动清理。
struct TempDir {
    path: PathBuf,
}

impl TempDir {
    fn new(tag: &str) -> Self {
        use std::sync::atomic::{AtomicU64, Ordering};

        static SEQ: AtomicU64 = AtomicU64::new(0);

        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .expect("系统时间不应早于 UNIX 纪元")
            .as_nanos();
        // 并行测试下纳秒时间戳可能重复，加进程内序号保证目录唯一
        let seq = SEQ.fetch_add(1, Ordering::Relaxed);
        let path = std::env::temp_dir().join(format!("x-cli-it-{tag}-{nanos}-{seq}"));
        fs::create_dir_all(&path).expect("创建临时目录失败");
        Self { path }
    }

    fn write(&self, name: &str, content: &str) -> PathBuf {
        let p = self.path.join(name);
        if let Some(parent) = p.parent() {
            fs::create_dir_all(parent).expect("创建父目录失败");
        }
        fs::write(&p, content).expect("写文件失败");
        p
    }

    fn join(&self, name: &str) -> PathBuf {
        self.path.join(name)
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.path);
    }
}

fn run(args: &[&str]) -> Output {
    Command::new(BIN)
        .args(args)
        .output()
        .expect("执行 x 二进制失败")
}

fn as_str(p: &Path) -> &str {
    p.to_str().expect("路径不是合法 UTF-8")
}

fn stdout_of(out: &Output) -> String {
    String::from_utf8_lossy(&out.stdout).into_owned()
}

fn stderr_of(out: &Output) -> String {
    String::from_utf8_lossy(&out.stderr).into_owned()
}

fn repo_root() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .and_then(Path::parent)
        .expect("crate 应位于 <repo>/crates/x-cli")
        .to_path_buf()
}

/// 跑一次 emit，返回进程输出与输出目录
fn emit(dir: &TempDir, format: &str) -> (Output, PathBuf) {
    let spec = dir.write("petstore.yaml", PETSTORE);
    let out_dir = dir.join(&format!("out-{format}"));
    let out = run(&[
        "emit",
        as_str(&spec),
        "--out",
        as_str(&out_dir),
        "--format",
        format,
    ]);
    (out, out_dir)
}

// ─────────────────────────── parse ───────────────────────────

#[test]
fn parse_prints_endpoint_ids() {
    let dir = TempDir::new("parse");
    let spec = dir.write("petstore.yaml", PETSTORE);

    let out = run(&["parse", as_str(&spec)]);

    assert!(out.status.success(), "stderr: {}", stderr_of(&out));
    assert!(
        stdout_of(&out).contains("pet__get__pets"),
        "parse 输出里应包含 endpoint id"
    );
}

#[test]
fn parse_rejects_missing_file() {
    let out = run(&["parse", "definitely-not-here.yaml"]);
    assert!(!out.status.success(), "文件不存在时 parse 应当失败");
}

// ─────────────────────────── emit ───────────────────────────

#[test]
fn emit_markdown_writes_index_endpoints_and_ir() {
    let dir = TempDir::new("emit-markdown");
    let (out, out_dir) = emit(&dir, "markdown");

    assert!(out.status.success(), "stderr: {}", stderr_of(&out));
    assert!(out_dir.join("SKILL.md").is_file(), "缺 SKILL.md");
    assert!(
        out_dir
            .join("endpoints")
            .join("pet__get__pets.md")
            .is_file(),
        "markdown 格式应逐个 endpoint 出文件"
    );
    assert!(
        out_dir.join(".x-cli").join("ir.json").is_file(),
        "任何格式都必须写出 .x-cli/ir.json"
    );
}

#[test]
fn emit_anthropic_writes_single_skill_md() {
    let dir = TempDir::new("emit-anthropic");
    let (out, out_dir) = emit(&dir, "anthropic");

    assert!(out.status.success(), "stderr: {}", stderr_of(&out));
    assert!(out_dir.join("SKILL.md").is_file(), "缺 SKILL.md");
    assert!(
        !out_dir.join("endpoints").exists(),
        "anthropic 格式应为单文件，不应有 endpoints 目录"
    );
    assert!(
        out_dir.join(".x-cli").join("ir.json").is_file(),
        "任何格式都必须写出 .x-cli/ir.json"
    );
}

#[test]
fn emit_openai_writes_functions_json() {
    let dir = TempDir::new("emit-openai");
    let (out, out_dir) = emit(&dir, "openai");

    assert!(out.status.success(), "stderr: {}", stderr_of(&out));
    assert!(
        out_dir.join("functions.json").is_file(),
        "openai 格式应输出 functions.json"
    );
    assert!(
        out_dir.join(".x-cli").join("ir.json").is_file(),
        "任何格式都必须写出 .x-cli/ir.json"
    );
}

#[test]
fn emit_mcp_writes_tools_server_config_and_ir() {
    let dir = TempDir::new("emit-mcp");
    let (out, out_dir) = emit(&dir, "mcp");

    assert!(out.status.success(), "stderr: {}", stderr_of(&out));
    assert!(
        out_dir.join("mcp-tools.json").is_file(),
        "缺 mcp-tools.json"
    );
    assert!(
        out_dir.join("mcp-server.json").is_file(),
        "缺 mcp-server.json"
    );
    assert!(
        out_dir.join(".x-cli").join("ir.json").is_file(),
        "任何格式都必须写出 .x-cli/ir.json"
    );
}

#[test]
fn emit_rejects_unknown_format_value() {
    // 回归用：README 曾把 `--format markdown` 写成 `--format md`
    let dir = TempDir::new("emit-bad-format");
    let spec = dir.write("petstore.yaml", PETSTORE);
    let out_dir = dir.join("out");

    let out = run(&[
        "emit",
        as_str(&spec),
        "--out",
        as_str(&out_dir),
        "--format",
        "md",
    ]);

    assert!(
        !out.status.success(),
        "`--format md` 不是合法值，应当被拒绝"
    );
}

// ─────────────────────────── help / 契约 ───────────────────────────

#[test]
fn help_lists_all_subcommands() {
    let out = run(&["--help"]);
    assert!(out.status.success(), "stderr: {}", stderr_of(&out));

    let s = stdout_of(&out);
    for cmd in ["parse", "emit", "serve", "validate"] {
        assert!(s.contains(cmd), "`x --help` 应列出子命令 `{cmd}`");
    }
}

#[test]
fn emit_help_lists_exactly_the_documented_formats() {
    let out = run(&["emit", "--help"]);
    assert!(out.status.success(), "stderr: {}", stderr_of(&out));

    let s = stdout_of(&out);
    assert!(
        s.contains("possible values: markdown, anthropic, openai, mcp"),
        "`emit --help` 的格式可选值与预期不一致，实际输出：\n{s}"
    );

    // README 命令表必须写成同一组值 —— 历史上写成过 `md`，用户照抄会直接报错
    let readme = fs::read_to_string(repo_root().join("README.md")).expect("读 README.md 失败");
    assert!(
        readme.contains("markdown\\|anthropic\\|openai\\|mcp"),
        "README 命令表里的 --format 取值与实际可选值不一致"
    );
    assert!(
        !readme.contains("--format md"),
        "README 不应再出现 `--format md`（clap 只接受 markdown）"
    );
}

// ─────────────────────────── validate ───────────────────────────

#[test]
fn validate_accepts_aligned_workflow() {
    let dir = TempDir::new("validate-ok");
    let spec = dir.write("petstore.yaml", PETSTORE);
    let wf = dir.write("workflow-ok.yaml", WORKFLOW_OK);

    let out = run(&[
        "validate",
        "--workflow",
        as_str(&wf),
        "--openapi",
        as_str(&spec),
    ]);

    assert!(out.status.success(), "stderr: {}", stderr_of(&out));
    assert!(
        stdout_of(&out).contains("验证通过"),
        "正向用例应输出验证通过"
    );
}

#[test]
fn validate_rejects_workflow_with_unknown_endpoint() {
    let dir = TempDir::new("validate-bad");
    let spec = dir.write("petstore.yaml", PETSTORE);
    let wf = dir.write("workflow-bad.yaml", WORKFLOW_BAD_ENDPOINT);

    let out = run(&[
        "validate",
        "--workflow",
        as_str(&wf),
        "--openapi",
        as_str(&spec),
    ]);

    assert!(
        !out.status.success(),
        "引用了不存在的 endpoint，validate 应当失败"
    );

    let err = stderr_of(&out);
    assert!(
        err.contains("nope__get__missing"),
        "错误信息应指出缺失的 endpoint，实际：\n{err}"
    );
}

// ─────────────────── 进程步骤的安全闸门（--allow-exec）───────────────────

#[test]
fn emit_rejects_exec_steps_without_allow_exec() {
    let dir = TempDir::new("emit-exec-denied");
    let spec = dir.write("petstore.yaml", PETSTORE);
    let wf = dir.write("wf-exec.yaml", WORKFLOW_EXEC);
    let out_dir = dir.join("out");

    let out = run(&[
        "emit",
        as_str(&spec),
        "--out",
        as_str(&out_dir),
        "--workflow",
        as_str(&wf),
        "--format",
        "mcp",
    ]);

    assert!(
        !out.status.success(),
        "含本地进程步骤的 workflow 默认应被拒绝"
    );
    assert!(
        stderr_of(&out).contains("--allow-exec"),
        "错误信息应提示显式放行，实际：\n{}",
        stderr_of(&out)
    );
}

#[test]
fn emit_accepts_exec_steps_with_allow_exec_and_writes_flag_into_server_config() {
    let dir = TempDir::new("emit-exec-allowed");
    let spec = dir.write("petstore.yaml", PETSTORE);
    let wf = dir.write("wf-exec.yaml", WORKFLOW_EXEC);
    let out_dir = dir.join("out");

    let out = run(&[
        "emit",
        as_str(&spec),
        "--out",
        as_str(&out_dir),
        "--workflow",
        as_str(&wf),
        "--format",
        "mcp",
        "--allow-exec",
    ]);

    assert!(out.status.success(), "stderr: {}", stderr_of(&out));

    let server =
        fs::read_to_string(out_dir.join("mcp-server.json")).expect("读 mcp-server.json 失败");
    assert!(
        server.contains("--allow-exec"),
        "生成的服务器配置必须带上放行参数，否则启动会被拒绝：\n{server}"
    );
}

#[test]
fn serve_refuses_exec_workflow_without_allow_exec() {
    // 先正常生成一个含进程步骤的 skill（带 --allow-exec），再用不带该参数的方式启动
    let dir = TempDir::new("serve-exec-denied");
    let spec = dir.write("petstore.yaml", PETSTORE);
    let wf = dir.write("wf-exec.yaml", WORKFLOW_EXEC);
    let out_dir = dir.join("out");

    let emit = run(&[
        "emit",
        as_str(&spec),
        "--out",
        as_str(&out_dir),
        "--workflow",
        as_str(&wf),
        "--format",
        "markdown",
        "--allow-exec",
    ]);
    assert!(emit.status.success(), "stderr: {}", stderr_of(&emit));

    let serve = run(&["serve", "--skill", as_str(&out_dir)]);

    assert!(
        !serve.status.success(),
        "未加 --allow-exec 时 serve 应拒绝启动"
    );
    assert!(
        stderr_of(&serve).contains("--allow-exec"),
        "错误信息应说明如何放行，实际：\n{}",
        stderr_of(&serve)
    );
}

// ─────────────────── 生成期聚类（--cluster）───────────────────

#[test]
fn emit_cluster_writes_draft_candidates_that_are_not_tools() {
    let dir = TempDir::new("cluster-drafts");
    let spec = dir.write("petstore.yaml", PETSTORE);
    let out_dir = dir.join("out");

    let out = run(&[
        "emit",
        as_str(&spec),
        "--out",
        as_str(&out_dir),
        "--format",
        "mcp",
        "--cluster",
    ]);
    assert!(out.status.success(), "stderr: {}", stderr_of(&out));

    let draft = out_dir
        .join("workflows")
        .join("_candidates")
        .join("pets_create_and_read.yaml");
    assert!(draft.is_file(), "应产出候选草稿: {}", draft.display());

    // 关键契约：草稿不能出现在 tools 清单里（tool 名即 ABI，必须人工确认）
    let tools = fs::read_to_string(out_dir.join("mcp-tools.json")).expect("读 mcp-tools.json");
    assert!(
        !tools.contains("pets_create_and_read"),
        "候选草稿不应出现在 mcp-tools.json 中"
    );
}

#[test]
fn emit_without_cluster_writes_no_candidates() {
    let dir = TempDir::new("cluster-off");
    let spec = dir.write("petstore.yaml", PETSTORE);
    let out_dir = dir.join("out");

    let out = run(&[
        "emit",
        as_str(&spec),
        "--out",
        as_str(&out_dir),
        "--format",
        "mcp",
    ]);
    assert!(out.status.success(), "stderr: {}", stderr_of(&out));
    assert!(
        !out_dir.join("workflows").join("_candidates").exists(),
        "不带 --cluster 时不应产生候选目录"
    );
}

#[test]
fn emit_cluster_does_not_change_tools_output() {
    let dir = TempDir::new("cluster-parity");
    let spec = dir.write("petstore.yaml", PETSTORE);

    let plain = dir.join("plain");
    let with_cluster = dir.join("with-cluster");

    let a = run(&[
        "emit",
        as_str(&spec),
        "--out",
        as_str(&plain),
        "--format",
        "mcp",
    ]);
    assert!(a.status.success(), "stderr: {}", stderr_of(&a));

    let b = run(&[
        "emit",
        as_str(&spec),
        "--out",
        as_str(&with_cluster),
        "--format",
        "mcp",
        "--cluster",
    ]);
    assert!(b.status.success(), "stderr: {}", stderr_of(&b));

    let plain_tools = fs::read_to_string(plain.join("mcp-tools.json")).expect("read plain");
    let cluster_tools =
        fs::read_to_string(with_cluster.join("mcp-tools.json")).expect("read cluster");
    assert_eq!(
        plain_tools, cluster_tools,
        "--cluster 只能多产出草稿文件，不能改变 tool 清单"
    );
}

// ─────────────────────────── 版本一致性 ───────────────────────────

#[test]
fn version_is_consistent_across_all_declared_sources() {
    let version = env!("CARGO_PKG_VERSION");
    let root = repo_root();

    let manifest = fs::read_to_string(root.join("Cargo.toml")).expect("读根 Cargo.toml 失败");
    assert_eq!(
        workspace_version(&manifest),
        version,
        "Cargo.toml 的 [workspace.package] version 与二进制版本不一致"
    );

    let lock = fs::read_to_string(root.join("Cargo.lock")).expect("读 Cargo.lock 失败");
    assert_eq!(
        lock_version(&lock).as_deref(),
        Some(version),
        "Cargo.lock 里 x-cli 的版本未同步（跑一次 cargo build 即可刷新）"
    );

    let pkg = fs::read_to_string(root.join("packages/x-cli-npm/package.json"))
        .expect("读 packages/x-cli-npm/package.json 失败");
    assert_eq!(
        npm_version(&pkg).as_deref(),
        Some(version),
        "npm 包的 version 未同步"
    );

    let agents = fs::read_to_string(root.join("AGENTS.md")).expect("读 AGENTS.md 失败");
    assert!(
        agents.contains(&format!("| 当前版本 | v{version}")),
        "AGENTS.md 的「当前版本」未同步到 v{version}"
    );
}

/// 从 `Cargo.toml` 的 `[workspace.package]` 段取 version
fn workspace_version(manifest: &str) -> String {
    let mut in_section = false;
    for line in manifest.lines() {
        let t = line.trim();
        if t.starts_with('[') {
            in_section = t == "[workspace.package]";
            continue;
        }
        if in_section {
            if let Some(rest) = t.strip_prefix("version") {
                if let Some(q) = rest.find('"') {
                    let tail = &rest[q + 1..];
                    if let Some(end) = tail.find('"') {
                        return tail[..end].to_string();
                    }
                }
            }
        }
    }
    panic!("Cargo.toml 的 [workspace.package] 段里没有 version");
}

/// 从 `Cargo.lock` 里取 `name = "x-cli"` 那条记录的 version
fn lock_version(lock: &str) -> Option<String> {
    let needle = "name = \"x-cli\"";
    let idx = lock.find(needle)?;
    let after = &lock[idx + needle.len()..];
    let line = after
        .lines()
        .map(str::trim)
        .find(|l| l.starts_with("version"))?;
    let q = line.find('"')?;
    let tail = &line[q + 1..];
    let end = tail.find('"')?;
    Some(tail[..end].to_string())
}

/// 从 npm 的 `package.json` 里取顶层 version
fn npm_version(pkg: &str) -> Option<String> {
    let idx = pkg.find("\"version\"")?;
    let after = &pkg[idx + "\"version\"".len()..];
    let q = after.find('"')?;
    let tail = &after[q + 1..];
    let end = tail.find('"')?;
    Some(tail[..end].to_string())
}
