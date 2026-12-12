# AGENTS.md

> 给在这个 repo 里干活的 AI / 人看的协作手册。**已存在的 `README.md` / `ARCHITECTURE.md` / `EXAMPLE.md` / `SUPERSET.md` 是给人读的主文档**——这个文件只放 AI 协作专用的 cheat sheet，不重复。
>
> 任何 AI agent 进入这个 repo 后，**第一件事**是读这个文件。

## 项目速览

| 项 | 值 |
|---|---|
| 是什么 | `x` CLI —— 把后端 OpenAPI / CLI 工具转成 agent 可加载的 skill（支持 MCP 协议）|
| Repo | `git@github.com:myg133/x-cli.git`（branch: `main`）|
| 当前版本 | v0.1.5（已发 tag: v0.1-A → v0.1-H2、v0.1.3、v0.1.4、v0.1.5，共 14 个）|
| License | MIT OR Apache-2.0 |
| Stack | Rust 1.75+（`rust-version = "1.75"`），edition 2021，tokio 异步运行时 |

## 工程结构

Cargo workspace，6 个 crate。**依赖方向只向下指**（`x-cli` 是叶节点，`x-cli-core` 不依赖任何内部 crate）。

```
crates/
├── x-cli/                    # 二进制 x，CLI 入口（parse / emit / serve）
├── x-cli-core/               # IR + OpenAPI 解析 + workflow 解析 + CliSpec 解析 + JSON-RPC schema
├── x-cli-runtime/            # stdio JSON-RPC / MCP + HTTP 客户端 + workflow executor + auth
├── x-cli-emitter/            # 契约层：SkillFormat enum + SkillEmitter trait
├── x-cli-emitter-md/         # markdown / anthropic / openai 三种格式的 impl
└── x-cli-emitter-mcp/         # MCP emitter（mcp-tools.json + 服务器配置）
```

| crate | 角色 | 关键文件 |
|---|---|---|
| `x-cli` | CLI 入口（`clap` 子命令）| `src/main.rs` |
| `x-cli-core` | 语义层，IR 全在这里 | `src/ir.rs`（数据模型）/ `openapi.rs`（OAS 解析 + 3.0→3.1 转换）/ `cli_parser.rs`（CliSpec 解析）/ `workflow.rs`（DAG 校验）/ `auth.rs`（认证配置解析）/ `protocol.rs`（JSON-RPC + 错误码）/ `error.rs` |
| `x-cli-runtime` | 传输 + 执行 | `src/transport.rs`（`serve_stdio` + generic `serve<R,W>`）/ `mcp_transport.rs`（MCP stdio + `handle_mcp_line`）/ `http_transport.rs`（MCP Streamable HTTP，`POST /mcp`，无 SSE）/ `session.rs`（认证会话 + token 刷新）/ `http.rs`（`HttpCaller`）/ `workflow_executor.rs`（拓扑执行 + `InputRef` 解析）|
| `x-cli-emitter` | emitter 契约（无渲染逻辑）| `src/lib.rs`（`SkillFormat` + `SkillEmitter`）|
| `x-cli-emitter-md` | skill 渲染 | `src/lib.rs`（`MarkdownEmitter`，处理 markdown / anthropic / openai）|
| `x-cli-emitter-mcp` | MCP 描述生成 | `src/lib.rs`（`McpEmitter` 实现 `SkillEmitter`；持有 `CliSpec` → `mcp-tools.json` + `mcp-server.json`）|

`lib.rs` 的 re-export 模式：`x-cli-core` 的 `lib.rs` 把所有公开类型 re-export（`pub use ir::ApiSpec`），**外部 crate 写 `use x_cli_core::ApiSpec` 而非 `x_cli_core::ir::ApiSpec`**。新加模块保持这个约定。

## npm 发布

x-cli 通过 npm 分发（`@myg133/x-cli`），采用**单一包 + 三平台二进制**模式：

- **单包** `@myg133/x-cli` — `install.js` 做 bin entry，运行时按 `process.platform-process.arch` 选 `bin/` 下的二进制并 spawn
- `files` 只收 `install.js` / `bin/` / `README.md` / `LICENSE`；`bin/` 内含 `x-linux-x64`、`x-win32-x64.exe`、`x-darwin-arm64` 三个产物
- **没有平台子包**，不使用 `os` / `cpu` 字段限制安装（历史上的子包设计已废弃，别按它改）
- 二进制**不进 git**（`.gitignore` 排除 `packages/**/bin/` 和 `packages/**/*.exe`），由 CI 发布时 `cp` 进 `bin/`

| 目录 | npm 包名 |
|---|---|
| `packages/x-cli-npm/` | `@myg133/x-cli`（单一事实源，内含三平台二进制）|

### 发布步骤

1. 更新 `packages/x-cli-npm/package.json` 的 version 字段
2. 同步更新 `Cargo.toml` workspace version
3. `git commit && git tag v<version>`
4. `git push --tags` → GitHub Actions CI 触发
5. CI 自动：测试 → 构建 3 平台二进制 → 发布到 npm → 创建 GitHub Release

CI 配置: `.github/workflows/ci.yml`（使用 npm Trusted Publishers OIDC 认证，需在 npm 包配置）。

## 跑命令

```bash
# 构建
cargo build --release                  # 产物 target/release/x(.exe)
cargo build --workspace --all-targets  # 含测试

# 测试（**必须** 0 网络，全量 ~0.5s 跑完）
cargo test --workspace --all-targets
cargo test -p x-cli-core
cargo test -p x-cli-emitter-md
cargo test -p x-cli-runtime

# 跑单个测试
cargo test -p x-cli-core parse_oas_3_0

# Lint / format
cargo fmt --all                        # 自动改
cargo fmt --all -- --check             # CI 跑这个
cargo clippy --workspace --all-targets # 当前 CI 是 warning-only
```

CI 配置在 `.github/workflows/ci.yml`，`main` 分支 push 和 PR 都会触发；打 `v*` tag 时额外触发 npm 发布 + GitHub Release。

job 构成：

| job | 平台 | 何时跑 |
|---|---|---|
| `test` | ubuntu-latest + windows-latest | 每次 push / PR |
| `test-macos` | macos-latest | 非 PR 事件（macOS runner 紧俏，PR 跳过）|
| `audit` | ubuntu-latest | 每次跑，`cargo-deny check advisories`，当前 `continue-on-error` 仅提示 |
| `publish-npm` / `create-release` | ubuntu-latest | 仅 `v*` tag |

每个 test job 的步骤：fmt check → build → test → clippy（**阻塞**）→ 构建 release 二进制 → 上传 artifacts。env 里有 `RUSTFLAGS: -D warnings` —— **rustc / clippy warning 都会挂 CI**。

> 不要用 `matrix` 写 job 级 `if`：`jobs.<job_id>.if` 在矩阵展开前求值，只接受 `github` / `needs` / `vars` / `inputs`，引用 `matrix` 会让整个 workflow 被判为无效（startup failure）。这也正是 macOS 单独拆成一个 job 的原因。

## Rust 构建规范（lint 门禁 + 防缓存膨胀）

### Lint 门禁

- `cargo fmt --all -- --check` —— 提交前必过；
- `cargo clippy --workspace --all-targets -- -D warnings` —— CI 阻塞，**不许放宽规则来通过**；
- 默认不写实现注释；`///` / `//!` 只写公开 API 契约；`unsafe` 紧邻处写 `// SAFETY:`；
- 非测试代码不用 `unwrap()`，用 `Result` + `.with_context(...)`。

### 构建缓存（防膨胀）

**根因**：`target/` 里的 `incremental/` 和 `deps/` 随构建次数单调增长——实测一个项目能堆到 **33 GB**，
而真正的源码只有 76 MB。`cargo clean` 只是把问题推迟到下次全量重编。

规则：

1. **启用 sccache**（编译结果跨项目共享，不再每个项目各存一份依赖产物）：
   - 本机：`~/.cargo/config.toml` 写 `[build] rustc-wrapper = "sccache"` + `[env] SCCACHE_DIR = "<用户缓存目录>/sccache"`；
   - CI：`RUSTC_WRAPPER: sccache` + `SCCACHE_GHA_ENABLED: "true"`（sccache 直接写 Actions 自带缓存，key 自带编译输入与工具链版本）。
   - **`SCCACHE_DIR` 必须指向稳定目录**：别放 `.aw/tmp` 这类会被清掉的临时区。缓存目录一旦消失，sccache 会静默退化成直通——不报错、命中率归零。
   - **sccache 不缓存 incremental 编译**：dev profile 默认带 `-C incremental`，会直通不缓存。要让 dev 也命中，设 `CARGO_INCREMENTAL=0`（CI 已设）。
2. **定期 `cargo sweep`，不要用 `cargo clean`**：
   ```bash
   cargo sweep --time 7                              # 只删 7 天前的产物，保留近期增量
   pwsh -File scripts/rust-sweep.ps1 -DryRun        # 批量扫本机全部 Rust 项目，先看会删什么
   pwsh -File scripts/rust-sweep.ps1                # 真删
   ```
   `scripts/rust-sweep.local.json` 是本机根目录配置（已 gitignore），根目录也可由
   `RUST_SWEEP_ROOTS` 环境变量给出。
3. **构建产物不进 `.aw/tmp`**：agent-workspace 的 `.aw/tmp` 是临时区，往里放 `target/` 和 sccache
   会让工作区无限膨胀（实测踩过 10 GB）。sccache 一律放用户缓存目录。
4. **禁止把 `target/` 提交进 git**（`.gitignore` 已含 `/target`、`**/target/`）。

| 工具 | 作用 |
|---|---|
| `sccache` | 编译结果缓存，跨项目共享 |
| `cargo-sweep` | 按时间清理过期 target 产物 |
| `scripts/rust-sweep.ps1` | 批量 sweep 多个 Rust 根目录 |

## ABI 不变量（**不要破**）

1. **IR 是独立 crate，emitter 用 trait 抽象** —— 加新 emitter = 加 `impl SkillEmitter`，不动 core / runtime。
2. **skill ↔ x-cli 是 JSON-RPC over stdio** —— 每行一条消息，stdout 是数据 / stderr 是 logging，关闭 stdin = serve 退出。

外加几个隐式不变量（破一个 = 已发布的 skill 全部失效）:

- `Endpoint.id` 稳定 —— 格式 `<Domain>__<method>__<sanitized_path>`，文件可改名，**id 不能改**。agent 调接口全靠这个 id。
- JSON-RPC 错误码稳定 —— `-32700` / `-32600` / `-32601` / `-32602` / `-32001` / `-32002` / `-32010` / `-32011` / `-32012`，定义在 `protocol.rs::error_code`。agent 端 hardcode 这些码。
- `.x-cli/ir.json` 是 serve 加载 IR 的唯一入口 —— emit 阶段必须写出（任何 format 都要，因为 serve 跑 workflow 需要）。
- `workflows/<name>.yaml` 是 serve 启动时按文件加载 workflow 的约定位置。

## 代码风格

### 必须遵守

- **中文优先** —— doc comment、用户可见错误信息、CLI help、commit message 全用中文。**代码标识符用英文**。
- **不滥用 emoji** —— 注释 / log 里基本没有；CLI 输出里 `✓` / `✗` 是约定。
- **新加的 public item 必须有 `///` doc** —— `x-cli-core`、`x-cli-runtime`、`x-cli-emitter-md` 开了 `#![warn(missing_docs)]`。
- **`#![warn(missing_docs)]` 之外不要新加 lint 开关** —— 配合 CI 的 `-D warnings`，新 lint 容易把全员挂掉。
- 用 `anyhow::Result` / `x_cli_core::Result` + `.with_context(...)`，**非测试代码不用 `unwrap()`**。
- `tracing` 记日志（runtime / core）；CLI 的进度输出用 `println!` 走 stdout（约定）。

### 模块组织

- 公开 API 在 `lib.rs` re-export（`pub use ...::...;`）。
- 内部模块用 `pub(crate)` 而非 `pub` —— 减少 API surface。
- 一个模块一个文件，别堆 `mod foo { ... }` 在 `lib.rs` 里。

## 测试约定（**硬性**）

| 规则 | 原因 |
|---|---|
| 集成测试放 `tests/` 目录（**不**放 `#[cfg(test)] mod tests`）| 跟公开 API 解耦，模拟外部用户视角 |
| **0 网络依赖** —— 全量 ~0.5s | 不能让 `cargo test` 受网络影响 |
| fixture 用 `include_str!("fixtures/<name>.yaml")` 内联 | 跨平台相对路径会挂 |
| fixture 放 `tests/fixtures/` | 别散落 |
| 加新功能 = 至少 1 正向 + 1 反向测试 | 没测试的 PR 别合 |

### 已有测试 helper

- `temp_out()` —— 临时目录（每个 crate 自己有，用 `SystemTime::nanos` 命名保证唯一），见 `x-cli-emitter-md/tests/emit.rs`。
- `tokio::io::duplex(...)` + `serve()` 模拟 stdio JSON-RPC —— 见 `x-cli-runtime/tests/transport.rs` 的 `round_trip`。
- 本地 HTTP mock server —— 见 `x-cli-runtime/tests/workflow_executor.rs`。

## 任务速查

### 加新 emitter（MCP / Gemini / …）

- **MCP emitter**：新建 `x-cli-emitter-mcp` crate，实现 `impl McpEmitter { pub async fn emit_mcp(...) }`。`McpEmitter` 不走现有的 `SkillEmitter` trait（因为需要同时接收 `ApiSpec` + `Workflow[]` + `CliSpec`），后续设计稳定后再考虑统一 trait。
- **其他 emitter**：`x-cli-emitter-md/src/lib.rs` 加新 `impl SkillEmitter for XxxEmitter`（依赖很重就新建 crate），`SkillFormat` enum 加 variant。

### 加新 JSON-RPC method

1. `x-cli-core/src/protocol.rs` 加 `RpcMethod` 变体 + `*Params` / `*Result` schema。
2. `x-cli-runtime/src/transport.rs` 的 `handle_line` 加 match 分支。
3. 新错误码 → 在 `protocol.rs::error_code` 加常量。
4. 测试 → `x-cli-runtime/tests/transport.rs` 的 `round_trip` 加 case。

### 加新 workflow 特性（并行 / retry / timeout / …）

1. `WorkflowStep` 加字段（`ir.rs`）+ `workflow.rs` 解析逻辑。
2. `workflow_executor.rs` 的执行循环读新字段。
3. 校验规则（环、未知引用、自依赖）跟新字段一起加。
4. 至少 1 正向 + 1 反向测试。
5. README workflow 章节 + `EXAMPLE.md` 同步。

### workflow 步骤有两类动作（新增动作类型时必读）

`WorkflowStep` 的 `endpoint`（HTTP）与 `command`（本地进程）**二选一**：

| 动作 | 字段 | 输出信封 |
|---|---|---|
| HTTP | `endpoint` + `inputs` | `$steps.<n>.response.{status,body}` |
| 进程 | `command` / `cwd` / `env` / `timeout_secs` | `$steps.<n>.exec.{exit_code,stdout,stderr,json}` |

注意：

- `command` 是**参数数组**，不经过 shell；元素里可用 `$input.x` / `$steps.<n>.…`，`workflow.rs` 会校验引用。
- 进程步骤**不能**写 `inputs`（HTTP 专用），校验会拒绝。
- `allow_failure: true` 的步骤失败后继续执行，但**必须**仍出现在结果的 `steps` 里（带 `failed` / `exit_code` / `stderr`），否则等于隐藏故障。
- 失败时 `error.data` 保持向后兼容：HTTP 步骤仍带 `status` / `body`，另外追加 `steps`（已完成步骤明细）。
- **进程步骤是高危能力**：`x emit` 与 `x serve` 都默认拒绝，必须显式 `--allow-exec`。新增任何"能执行本机命令"的能力时，沿用这个默认拒绝的闸门，不要绕过。
- **`when` 表达式刻意做窄**（`core/src/condition.rs`）：只支持 `<引用> <比较符> <字面量>`，比较符 `== != > < >= <=`，**没有** `&&` / `||` / 括号 / 函数。想加表达式能力前先想清楚：这类语法一旦长大，workflow 就变成没人调得动的编程语言。
- **跳过要传递**：依赖被跳过步骤的步骤也必须跳过（`workflow_executor.rs` 里的 `skipped` 集合）。不传递会让下游拿着不存在的引用去执行。
- `retry` 只重试可重试失败（5xx / 传输错误 / 非零退出码）；**4xx 不重试**。`attempts` 含首次，范围 1..=10。
- 同层步骤按**数组顺序**执行：`execution_order` 排完序后必须从最小索引取，别改成反向（曾是 bug，已修）。
- **`tools/list` 的过滤与分页**（`mcp_transport.rs::select_tools`）：只接受客户端显式传入的参数，**不传时行为必须与全量返回一致**——默认切页会让不跟随 `nextCursor` 的客户端丢工具。过滤元数据（kind / domain）由 `tool_meta` 从 spec + 用户 workflow + CliSpec 现算，别缓存成全局状态。
- **嵌套 workflow**：步骤的第三种动作是 `workflow: <名字>`，输入用 `with` 映射，输出走 `$steps.<n>.workflow.outputs.<field>`。跨 workflow 的存在性/环/深度由 `workflow::validate_workflows` 校验，**必须在拿到全部 workflow 之后调用**（`emit` 与 `serve` 启动时各一次）。执行器里 `run_inner` 返回装箱 future，因为嵌套是递归的（`async fn` 直接递归会 E0733）。

### 生成期聚类（`x-cli-core/src/cluster.rs`）

`x emit --cluster` 从 spec 推断多接口组合，产出草稿到 `workflows/_candidates/`。

**硬约束：草稿永远不自动生效。**

- tool 名 = workflow 名 = ABI，自动起的名字必须人工确认后才能进 `workflows/`；
- `_candidates` 是子目录，`load_workflows`（`main.rs`）只读 `workflows/*.yaml` 文件、跳过子目录，所以草稿既不会被 serve 加载，也不会进 `mcp-tools.json`；
- 每份草稿在写盘前都会过 `validate_with_spec`，保证人工移进 `workflows/` 后 serve 能起来；
- 只做**有确定数据依赖**的推断（生产者的主键字段 = 消费者的同名参数、且集合根相同）。按 tags 分组之类的模糊启发式不要加——产出的是噪音，不是能力。

### 加新 CLI 子命令

1. `x-cli/src/main.rs` 的 `Cmd` enum 加变体 + `#[arg(...)]`。
2. `main()` 的 match 同步加。
3. README 命令表格 + 一行。

### 升级 OpenAPI spec 解析（3.2 / 3.3 / …）

- `x-cli-core/src/openapi.rs` 加新转换函数（仿 `convert_oas_3_0_to_3_1`），入口调用。
- 加 fixture 到 `tests/fixtures/`（用真实世界的 spec）。
- 先看 `oas3` crate 版本支不支持再决定写不写自定义转换。

## 提交 / 分支约定

- commit message 格式: `v0.1-X: <一句话描述>`（看 `git log --oneline`）。
- 描述中文，**首字母不大写**，动词开头（"解析"、"启动"、"加固"……）。
- 一个 commit 一个 feature。**不要**把 fmt / 改 typo 跟 feature 混一起。
- 工作分支命名: `v0.1-X-desc` 或按 issue 号。
- **CI 必须绿** —— `cargo fmt --check` + `cargo build` + `cargo test` 三件套都过。

## 调试速查

```bash
# 看 IR（debug）
.\target\release\x.exe parse examples/petstore.yaml | Select-Object -First 50

# 用 petstore 跑端到端
.\target\release\x.exe emit examples/petstore.yaml --out .\out/petstore-skill `
    --workflow examples/petstore-workflow.yaml
echo '{"jsonrpc":"2.0","id":1,"method":"ping"}' | .\target\release\x.exe serve --skill .\out/petstore-skill

# 真实大文档（Superset 1.27MB / 276 endpoint）
.\target\release\x.exe emit examples/superset.json --out .\out/superset-skill --format anthropic

# workflow 端到端
echo '{"jsonrpc":"2.0","id":1,"method":"workflow.run","params":{
  "workflow":"买宠物并查询订单","inputs":{"petName":"fluffy"}
}}' | .\target\release\x.exe serve --skill .\out/petstore-skill
```

## MCP 化架构

x-cli 正在向 **MCP（Model Context Protocol）** 演进，分层设计：

```
Layer 1（分析构建层）──── FDE 工程师 + agent + meta-skill
│
├── OpenAPI spec   → x parse → ApiSpec IR
├── CLI 文档       → agent 写 CliSpec YAML → x parse-cli-spec → CliSpec IR
├── 业务逻辑设计   → agent 写 workflow.yaml
│
└── x emit --format mcp → 产出：
    ├── mcp-tools.json     （MCP tool 定义）
    ├── mcp-server.json    （连接配置）
    └── .x-cli/ir.json     （runtime 加载用）
                │
                ▼
Layer 2（运行层）────── 业务用户 + agent + x serve --mcp
│
├── agent 加载业务 skill（mcp-tools.json）
├── x serve --mcp --skill <dir>  启动 MCP 服务器
│   ├── stdio 传输（默认）
│   └── HTTP Streamable [规划中]
│
└── agent 通过 MCP 协议调工具：
    ├── tools/list → 返回所有 HTTP endpoints + CLI tools + workflows
    └── tools/call → 执行 HTTP 调用或 CLI 子进程
```

### 新增 IR 类型

`x-cli-core/src/ir.rs` 加了三个类型给 CLI 工具用：

```rust
pub struct CliSpec { pub tools: Vec<CliTool> }

pub struct CliTool {
    pub name: String,              // MCP tools/list 里的 name
    pub description: Option<String>,
    pub command: String,           // 可执行文件（如 kubectl）
    pub subcommand: Vec<String>,   // ["get", "pods"]
    pub args: Vec<CliArg>,
    pub output: CliOutputType,
}

pub struct CliArg {
    pub name: String,
    pub flag: Option<String>,      // --namespace
    pub shorthand: Option<String>, // -n
    pub position: Option<u32>,     // 位置参数（与 flag 互斥）
    pub required: bool,
    pub default: Option<Value>,
    pub schema: SchemaRef,
    pub repeatable: bool,
}
```

CliSpec YAML 由 **FDE 的 agent** 分析 CLI 文档后手工写，x-cli 只负责解析校验。

## "不要做" 清单

- ❌ 改 `Endpoint.id` 生成规则 —— 已发布 skill 全部依赖。
- ❌ 给 `x-cli-core` 加 `tokio` / `reqwest` 依赖 —— core 是同步纯计算层。
- ❌ 改 `protocol.rs` 的错误码数值 —— agent 端 hardcode。
- ❌ emoji 当 commit message 主体。
- ❌ 让 `cargo test` 跑超过 0.5s —— 慢测试 = 测试写得不对。
- ❌ 在非测试代码里用 `unwrap()`。
- ❌ 破坏 `RUSTFLAGS: -D warnings`。
- ❌ 在测试里写真实网络调用。
- ❌ 提交前不跑 `cargo fmt --all`（CI 会挂）。

## 进一步阅读

按场景挑:

- 第一次进来 → `README.md`
- 安装 / 自动化接入指南 → `SETUP.md`
- 架构 / 约束细节 → `ARCHITECTURE.md`
- 端到端怎么用 → `EXAMPLE.md`
- 真实 OpenAPI（Superset）对接 → `SUPERSET.md`
- 公开 API 形状 → `crates/<crate>/src/lib.rs`

## 产物目录速查

`out/` 下**生成的业务 skill 不进 git**（`.gitignore` 的 `/out/*` 全排除）；手写的 meta-skill 在 `skills/` 下，跟运行时产物分开。

| 路径 | 性质 | 怎么用 |
|---|---|---|
| `skills/x-cli-meta-skill/` | **手写的 meta-skill**（`x-cli skill factory`），**纯文档、不含 binary**：`SKILL.md` + `distribution.md` + 5 个 examples + 5 个 references 文档 + `references/x-cli.clispec.yaml` + 2 个 templates | agent 加载它来**造**业务 skill（教 agent 用 x-cli） |
| `out/<name>/`、`generated/<name>/` | 运行时产物（`x emit` 写出，如 superset 的 276 endpoint skill） | 不进 git，随时可删可重生成 |

`skills/x-cli-meta-skill/` 是本仓库**独有的** — 不是 x-cli 自带，是项目作者为了"让 agent 自动化造 skill"额外写的。它的 frontmatter 是 `name: x-cli-meta-skill`（`# x-cli skill factory` 只是正文标题，**不是** frontmatter 的 name），**当 agent 收到"用 x-cli 把 OpenAPI 转成 skill"的请求时自动加载**。

> 为什么不在 `out/` 下：`out/` 的语义是"可随时删除、可重新生成的产物"，而 meta-skill 是**手写源文件**；`x-cli-core` 的测试还通过 `include_str!` 在编译期引用它的 CliSpec，放产物目录里语义打架。

业务 skill 改完要重新 emit；meta-skill 改完直接提交（`skills/` 正常跟踪，不需要 gitignore 白名单）。

meta-skill **不自带 binary**，命令统一走 PATH 上的 `x`（先 `pnpm install -g @myg133/x-cli` 或 `cargo install --path crates/x-cli`）；业务 skill 默认输出到 `./generated/<name>/`（meta-skill 内）。**详见 `skills/x-cli-meta-skill/distribution.md`**。
