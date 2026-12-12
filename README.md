# x-cli

[![CI](https://github.com/myg133/x-cli/actions/workflows/ci.yml/badge.svg)](https://github.com/myg133/x-cli/actions/workflows/ci.yml)
[![Latest tag](https://img.shields.io/github/v/tag/myg133/x-cli)](https://github.com/myg133/x-cli/tags)
[![License](https://img.shields.io/github/license/myg133/x-cli)](./LICENSE)
[![Rust](https://img.shields.io/badge/rust-1.75%2B-orange)](https://www.rust-lang.org)

**把后端 OpenAPI / CLI 工具转成 agent 可加载的 skill，支持 MCP 协议。**

AI agent 通过 skill 调用外部工具，skill 内部可以是 HTTP API 调用或 CLI 子进程执行。x-cli 的想法是：**把后端文档（OpenAPI / CLI）变成 agent 能直接用的工具**——分析、整理、生成多平台 skill 描述，agent 一加载就能调后端。

```
                    ┌─► Markdown skill        ← 给人读
OpenAPI ──► x parse ┼─► Anthropic skill      ← Claude 系
(yaml/json)     │   ├─► OpenAI tools         ← function calling
                │   └─► MCP skill             ← MCP 协议
                │            │
CLI 文档 ──►    │    ┌──────┘
(agent 写 YAML) └─► x emit ──► agent 加载 skill ──► x serve ──► 后端 / CLI
```

## 它解决什么

- **FDE 工程师**：用 meta-skill + x-cli 分析后端系统（OpenAPI / CLI），封装成业务 skill，交付给业务用户
- **业务用户**：加载 skill → 启动 x-cli MCP 服务 → 通过 agent 自然语言完成业务目标
- **多后端**：OpenAPI（已有）+ CLI 工具统一 IR，统一 MCP 暴露
- **多步场景**：用 `workflow.yaml` 描述多步任务（带 DAG 依赖、$input / $steps 引用），agent 一次调用拿结果
- **多平台**：四种输出格式（markdown / Anthropic / OpenAI tools / MCP）覆盖主流 agent 平台

## 安装 / 构建

### npm 安装（推荐）

```bash
npm install -g @myg133/x-cli
# 或
pnpm install -g @myg133/x-cli
```

npm 会自动检测平台并安装对应二进制（Windows x64 / Linux x64 / macOS ARM64）。

### 从源码构建

需要 Rust 1.75+。

```bash
git clone <repo>
cd x-cli
cargo build --release
# 产物：target/release/x.exe (Windows) / target/release/x (Unix)
```

放进 `PATH` 后 `x` 命令全局可用。

## 快速开始

```bash
# 1. 把 OpenAPI 转成 skill（默认 markdown 格式）
x emit examples/petstore.yaml --out ./out/petstore-skill

# 2. 启动 JSON-RPC 服务（agent 调这个）
x serve --skill ./out/petstore-skill

# 3. agent 调一个 endpoint
echo '{"jsonrpc":"2.0","id":1,"method":"call","params":{
  "endpoint_id":"pet__get__pets_petId",
  "path_params":{"petId":"123"}
}}' | x serve --skill ./out/petstore-skill
```

## 命令

| 命令 | 作用 |
|---|---|
| `x parse <openapi>` | 解析 OpenAPI 并打印 IR（debug 用） |
| `x emit <openapi> --out DIR [--workflow wf.yaml]... [--format markdown\|anthropic\|openai\|mcp] [--cli-tools cli.yaml] [--allow-exec]` | 生成 skill 目录 |
| `x serve --skill DIR [--base-url URL]` | 启动 stdio JSON-RPC 服务 |
| `x serve --skill DIR --mcp` | 启动 stdio MCP 服务（已实现） |
| `x serve --skill DIR --allow-exec` | 允许执行 workflow 里的本地进程步骤（默认拒绝）|
| `x serve --skill DIR --http 127.0.0.1:8080` | 以 MCP Streamable HTTP 提供服务（隐含 `--mcp`，`POST /mcp`）|
| `x validate --workflow wf.yaml --openapi spec.yaml` | 校验 workflow 语法与 endpoint 引用（emit 前跑一次，能提前暴露错误）|

> `x serve --skill DIR --http 127.0.0.1:8080` 可以用 MCP Streamable HTTP 方式对外提供服务，路由 `POST /mcp`。
> **只实现了最小子集**：没有 SSE 流式响应、没有会话（`Mcp-Session-Id`）管理、不校验 `initialize` 顺序。
> 工具调用是请求/响应模式，长任务会一直占着该请求直到完成。

## 四种输出格式

### Markdown（默认）

```
out/petstore-skill/
├── SKILL.md              # 总索引（业务域、接口列表、调用约定）
├── endpoints/
│   ├── pet__get__pets.md
│   └── pet__get__pets_petId.md
└── .x-cli/
    └── ir.json          # runtime 加载用
```

适合：人读、agent 参考、嵌入文档站。**带完整 `$ref` 解析后的 schema 树**。

### Anthropic

```bash
x emit examples/superset.json --out ./out/skill --format anthropic
```

输出单个 `SKILL.md`，含 YAML frontmatter：

```yaml
---
name: Superset
description: API 版本 1，276 个接口，覆盖 ... 当用户问及这些业务时使用此 skill。
---
```

`description` 字段是关键——Claude 看这个决定何时加载 skill。

适合：Claude 系 agent（Anthropic API / Claude Code / .claude/skills/）。

### OpenAI Tools

```bash
x emit examples/petstore.yaml --out ./out/petstore-tools --format openai
```

输出单个 `functions.json`：

```json
{
  "tools": [
    {
      "type": "function",
      "function": {
        "name": "pet__get__pets_petId",
        "description": "GET /pets/{petId} — 获取一只宠物",
        "parameters": {
          "type": "object",
          "properties": {
            "petId": { "type": "string", "description": "宠物 ID" }
          },
          "required": ["petId"]
        }
      }
    }
  ]
}
```

适合：OpenAI function calling / ChatGPT plugins / 其他 tools 协议。

### MCP

```bash
x emit examples/petstore.yaml --out ./out/petstore-mcp --format mcp
```

输出 `mcp-tools.json`（tool 定义）+ `mcp-server.json`（连接配置）+ `.x-cli/ir.json`（runtime 加载用），配合 `x serve --skill DIR --mcp` 使用。

MCP 走独立的 `McpEmitter`，不经过 `SkillEmitter` trait —— 它需要同时拿到 `ApiSpec` + `Workflow[]` + `CliSpec` 三份输入。

#### 大 spec 下的工具清单（过滤与分页）

Superset 那类 276 接口的 spec，一个 `tools/list` 会把几百个 tool 塞满 agent 上下文。`tools/list` 支持可选参数**按需收窄**：

| 参数 | 作用 |
|---|---|
| `filters.query` | 在 tool 名 + 描述里做不区分大小写的子串匹配 |
| `filters.kind` | `workflow` / `endpoint` / `cli` |
| `filters.domain` | 只要某个 domain 下的透传工具（workflow / cli 不属于任何 domain，会被排除）|
| `pageSize` | 每页条数（1–200）|
| `cursor` | 上一页响应里的 `nextCursor`，用于取下一页 |

```json
{"jsonrpc":"2.0","id":1,"method":"tools/list",
 "params":{"filters":{"kind":"workflow"},"pageSize":20}}
```

**不传任何参数时行为与以前完全一致**：返回全部工具、响应里没有 `nextCursor`。分页只在客户端显式给 `pageSize` 时生效——很多客户端不跟随 cursor，默认切页会让它们"丢工具"。`cursor` 当前是不透明字符串（偏移量），传非法值返回 `-32602`。

适合：支持 **stdio 传输**的 MCP 客户端（当前 `x serve --mcp` 只实现 stdio，HTTP Streamable 尚未实现）。

---

## workflow：多步任务

简单场景下 agent 自己串多个 endpoint 调用就行。**复杂场景**（创建订单 + 拿订单详情 + 调支付）用 workflow.yaml 描述，agent 一次 `workflow.run` 拿结果。

### 基础 workflow

```yaml
name: 买宠物并查询订单
description: |
  1. 创建一只宠物
  2. 用返回的 id 查订单
inputs:
  - name: petName
    type: string
    default: "fluffy"
steps:
  - name: create_pet
    endpoint: pet__post__pets
    inputs:
      body:
        name: "$input.petName"
  - name: get_pet
    endpoint: pet__get__pets_petId
    inputs:
      path_params:
        petId: "$steps.create_pet.response.body.id"
```

emit 时加 `--workflow`，serve 时不用特别处理：

```bash
x emit examples/petstore.yaml --out ./out/skill --workflow examples/petstore-workflow.yaml
```

agent 调一次：

```json
{
  "method": "workflow.run",
  "params": {
    "workflow": "买宠物并查询订单",
    "inputs": { "petName": "fluffy" }
  }
}
```

返回：

```json
{
  "result": {
    "status": "ok",
    "steps": [
      { "name": "create_pet", "endpoint": "pet__post__pets", "status": 201, "body": {...} },
      { "name": "get_pet", "endpoint": "pet__get__pets_petId", "status": 200, "body": {...} }
    ],
    "outputs": {...}  // = 最后一步 body
  }
}
```

### InputRef 三种

```yaml
inputs:
  body:
    # 1. 引用工作流外部输入
    name: "$input.petName"

    # 2. 引用上一步响应
    petId: "$steps.create_pet.response.body.id"

    # 3. 静态值（其他都算静态）
    tag: "demo"
```

### DAG 依赖（拓扑执行）

数组顺序默认串行。**用 `depends_on` 显式声明依赖 → runtime 按拓扑序执行**。

```yaml
name: 平行获取宠物和订单
steps:
  - name: summarize
    depends_on: [fetch_pet, fetch_order]
  - name: fetch_pet
  - name: fetch_order
```

按拓扑序：`fetch_pet` + `fetch_order` 同层（按数组位置），`summarize` 在它们之后。

校验：
- 未知引用 → 拒绝
- 自依赖 → 拒绝
- 环 → 拒绝

### 本地进程步骤（exec）

一个 workflow 的步骤**不只调接口**，也可以直接跑本机进程。两类步骤在同一个 DAG 里混用，对外仍然只暴露一个 tool —— 这就是把"多个步骤"聚合成一个原子能力的方式。

步骤里的 `endpoint` 与 `command` **二选一**：

```yaml
name: 采集并归档
description: 先调接口拿清单，再用本机命令落盘
steps:
  - name: fetch
    endpoint: pet__get__pets
  - name: archive
    command: ["cp", "$input.target", "$steps.fetch.response.body.root"]
    cwd: /tmp
    timeout_secs: 30
    allow_failure: false
```

可用的步骤字段：

| 字段 | 说明 |
|---|---|
| `command` | 命令 + 参数**数组**，不经过 shell（避免拼接注入）；元素里可用 `$input.x` / `$steps.<name>.…` |
| `cwd` | 工作目录 |
| `env` | 追加环境变量（map） |
| `timeout_secs` | 超时秒数，超时会杀掉子进程 |
| `allow_failure` | `true` = 该步骤失败不终止，失败信息仍写进结果 |

进程步骤的输出用 `exec` 信封引用：

| 引用 | 含义 |
|---|---|
| `$steps.<name>.exec.exit_code` | 退出码 |
| `$steps.<name>.exec.stdout` | 标准输出 |
| `$steps.<name>.exec.stderr` | 标准错误 |
| `$steps.<name>.exec.json.<path>` | stdout 是合法 JSON 时，按路径取值 |

> **安全**：进程步骤能在运行 skill 的机器上执行任意命令，所以默认**拒绝**。必须显式加 `--allow-exec` 才会生成（`x emit`）和启动（`x serve`）；带进程步骤的 skill，`mcp-server.json` 里会自动带上该参数。

执行结果里每一步都带 `kind`（`http` / `exec`）与 `failed` 标记；某一步失败时，错误的 `data.steps` 会带回**已完成步骤**，便于 agent 判断进度。

### 输入与输出：由你定义，不靠巧合

默认行为是"输入只有一个字符串类型、输出取最后一步 body"——这对 agent 不友好：它看到的是技术参数，拿到的也不一定是想要的东西。

**输入**支持 `enum`、显式 `required` 和任意 JSON Schema 片段：

```yaml
inputs:
  - name: mode
    type: string
    enum: ["fast", "slow"]          # 进 MCP inputSchema 的 enum
    required: true                   # 不写时：有 default 就非必填
  - name: note
    type: string
    schema: { maxLength: 20 }        # 原样并入 property
```

**输出**可以显式投影，返回的就是你声明的字段：

```yaml
outputs:
  the_id: "$steps.create.response.body.id"
  status: "$steps.check.exec.stdout"
  note: "done"                       # 静态值也支持
```

不写 `outputs` 时保持历史行为（返回最后一步的 body）。写了之后，agent 拿到的就是这张表——不再需要自己去 `steps` 数组里翻。

### 条件执行与重试

```yaml
steps:
  - name: check
    command: ["which", "vllm"]
    allow_failure: true              # 失败不终止
  - name: install
    when: "$steps.check.exec.exit_code != 0"   # 只有"没装"才装
    command: ["pip", "install", "vllm"]
    retry:
      attempts: 3
      backoff_ms: 500                # 线性退避：第 n 次失败等 n*500ms
```

`when` 的文法**被刻意限制得很窄**：`<引用> <比较符> <字面量>`，比较符只有 `==` `!=` `>` `<` `>=` `<=`。

- **不支持** `&&` / `||` / 括号 / 函数调用。条件复杂就该拆成独立步骤。
- 顺序比较（`>` 等）只对数字成立；`"9" > "10"` 这种字符串比较会直接报错，不给你反直觉结果。
- `when` 为假 → 该步骤被**跳过**；依赖它的步骤**也会跳过**（避免下游拿着不存在的引用去执行）。
- 跳过的步骤仍出现在结果里，带 `skipped: true`；被跳过的步骤在 `outputs` 投影里会被**省略该字段**。

`retry` 只重试"值得重试"的失败：

| 失败类型 | 是否重试 |
|---|---|
| HTTP 5xx / 传输错误 | ✅ |
| 进程非零退出码 | ✅ |
| HTTP 4xx | ❌ 请求本身有问题，重试没有意义 |
| 找不到 endpoint / 输入解析失败 | ❌ |

`attempts` 含首次执行，范围 1..=10；退避是线性的，单次上限 60 秒。与 `allow_failure` 的关系是：**先重试到耗尽，再按 allow_failure 决定是否继续**。

### 嵌套 workflow（复合调复合）

一个 workflow 的步骤还可以**直接调用另一个 workflow**——把已验证的小能力组合成更大的原子能力，不必重抄步骤：

```yaml
name: 部署并验证
steps:
  - name: download
    workflow: 下载模型
    with:
      model: "$input.model_id"
  - name: serve
    workflow: 启动服务
    with:
      path: "$steps.download.workflow.outputs.path"
outputs:
  port: "$steps.serve.workflow.outputs.port"
```

- `with` 是子 workflow 的输入映射，值支持 `$input.x` / `$steps.<n>.…`
- 子 workflow 的输出用 `$steps.<n>.workflow.outputs.<field>` 引用
- 嵌套步骤的结果里带 `nested` 字段，包含子 workflow 的完整步骤明细（失败时也能看到走到哪一步）

约束（在 `validate_workflows` 里校验，emit 与 serve 启动时都会跑）：

| 约束 | 行为 |
|---|---|
| 引用的 workflow 不存在 | 拒绝 |
| 嵌套成环（A→B→A） | 拒绝，报错里打印环路径 |
| 嵌套超过 8 层 | 拒绝 |
| 嵌套步骤写 `inputs` | 拒绝（输入请写在 `with`）|

嵌套步骤失败**不**自动重试：子 workflow 内部可能已经有自己的 retry，父层再套一层只会放大重试次数。

### 生成期聚类（`--cluster`）

`x emit --cluster` 会从 OpenAPI 里推断**有真实数据依赖**的多接口组合，产出 workflow 草稿：

```bash
x emit examples/petstore.yaml --out ./out/skill --cluster
```

```
  候选 pets_create_and_read ← `pet__post__pets` 的 2xx 响应含字段 `id`，`pet__get__pets_petId` 的参数 `petId` 指向同一资源 `pets`
  候选 orders_create_and_read ← ...
✓ 生成 2 个候选草稿到 out/skill/workflows/_candidates/
```

只识别一种形状：**创建返回 id → 查询消费同一个 id**（`POST /pets` + `GET /pets/{petId}`）。这种组合在 spec 里有确定的数据依赖，可以机械推断。

草稿落在 `workflows/_candidates/`，**`x serve` 不会加载**（它只读 `workflows/` 目录下的 `.yaml` 文件，子目录被忽略），也不会出现在 `mcp-tools.json` 里。**tool 名即 ABI**，所以必须人工确认：

1. 打开草稿看 `description` 里的推断理由，判断这个组合在业务上是否真的成立
2. 把 tool 名改成业务语言（`pets_create_and_read` 只是占位）
3. 移进 `workflows/`，重新 emit

不做的事（有意为之）：不按 tags 粗暴分组（产出的多是噪音）、不猜业务语义（"加标签"要调 3 个接口，spec 里看不出来）、不自动生效。

---

## 错误码

| 码 | 含义 |
|---|---|
| -32700 | JSON 解析错误 |
| -32600 | 无效的 JSON-RPC 请求 |
| -32601 | Method 不存在 |
| -32602 | 参数不合法 |
| -32001 | 端点不存在 |
| -32002 | HTTP 错误（连接 / 超时） |
| -32010 | workflow 不存在 |
| -32011 | workflow step 失败（HTTP 4xx/5xx） |
| -32012 | workflow 缺外部输入 |

---

## npm 发布流程

x-cli 通过 npm 分发二进制，版本号以 `packages/x-cli-npm/package.json` 为**单一事实源**。

### 版本同步规则

| 文件 | 版本来源 |
|---|---|
| `packages/x-cli-npm/package.json` | **事实源** — 手动维护 |
| `Cargo.toml`（workspace） | 手动同步（与 npm 版本一致） |
| git tag | 手动打 `v<version>` |

### 发布步骤

1. **更新版本号**：修改 `packages/x-cli-npm/package.json` 和 `Cargo.toml` 的 version 字段
2. **提交 + 打 tag**：`git commit && git tag v0.1.X`
3. **推送**：`git push --tags` → GitHub Actions CI 触发
4. **CI 自动**：构建 3 平台二进制 → 发布到 npm → 创建 GitHub Release

详见 [ci.yml](/.github/workflows/ci.yml)。

## 实际能力验证

- ✅ **OAS 3.0 / 3.1** 兼容（自动 3.0 → 3.1 转换：`parameters[].content` → `parameters[].schema`）
- ✅ **`$ref` 递归解析 + 循环引用** 不爆栈
- ✅ **真实大文档**：Apache Superset（1.27 MB / 276 endpoint / 305 `$ref`）0.19 秒解析
- ✅ **多 emitter**：4 种格式（markdown / Anthropic / OpenAI tools / MCP），1 个 binary
- ✅ **workflow DAG**：依赖校验、环检测、拓扑执行
- ✅ **CliSpec 解析** — FDE agent 按 schema 写 CLI 工具 YAML，x-cli 解析校验
- ✅ **MCP emitter** — mcp-tools.json + 服务器配置（下一阶段：MCP transport）
- ✅ **45+ 个测试**，0 网络依赖（CI 友好），0.04 秒跑完

---

## 工程结构

```
crates/
├── x-cli/                    # 主二进制 x（emit / serve / parse）
├── x-cli-core/               # IR + OpenAPI/CliSpec/Workflow 解析 + protocol
├── x-cli-runtime/            # JSON-RPC/MCP transport + HTTP 客户端 + CLI exec + WorkflowExecutor
├── x-cli-emitter-md/         # markdown / anthropic / openai 三种 emitter
└── x-cli-emitter-mcp/         # MCP emitter
```

依赖方向：`x-cli` → `{core, runtime, emitter-md}`，runtime 和 emitter 都基于 core 的 IR。

详细架构和 ABI 约定见 [ARCHITECTURE.md](./ARCHITECTURE.md)。

## 开发

```bash
# 跑全部测试
cargo test --workspace

# 跑某个 crate
cargo test -p x-cli-core
cargo test -p x-cli-emitter-md
cargo test -p x-cli-runtime

# Lint
cargo clippy --workspace

# 用真实 OpenAPI 验证
x emit examples/superset.json --out ./out/skill --format anthropic
```

## ABI 不变量

x-cli 守住的几条不变量（保证后续改造不破坏 skill ↔ x-cli 协议）：

1. **IR 独立 crate，emitter 用 trait 抽象** — 加 emitter 不改 core
2. **skill ↔ x-cli 是 JSON-RPC / MCP over stdio** — 不是 CLI 拼参数串，给后续 sidecar / sandbox / 多 agent 留空间
3. **`Endpoint.id` 稳定** — 依赖 id 匹配的已发布 skill 不会因升级中断
4. **错误码稳定** — agent 端 hardcode 的 JSON-RPC 错误码不会变
5. **`.x-cli/ir.json` 是 serve 加载 IR 的唯一入口** — 所有 emitter 必须写出这个文件

## License

MIT OR Apache-2.0
