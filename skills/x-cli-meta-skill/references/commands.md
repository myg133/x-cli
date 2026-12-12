# x-cli 命令参考

> 来源：`crates/x-cli/src/main.rs` 的 clap 定义 + `crates/x-cli-core/src/protocol.rs` + `crates/x-cli-runtime/src/mcp_transport.rs`。事实部分，未做推断。
>
> **前提**：binary 已通过 npm 装到 PATH（`pnpm install -g @myg133/x-cli`）。本文按 `x 0.1.5` 校验。

## x-cli CliSpec

x-cli 的完整命令定义在 `x-cli.clispec.yaml`。这个 CliSpec 可以：

1. **Agent 结构化了解 x-cli 能力** — 不依赖自然语言描述
2. **生成业务 skill 时引用** — 知道 x-cli 提供哪些命令
3. **用 MCP 方式调用 x-cli** — 通过 MCP protocol 调 x-cli 的命令

**CliSpec 路径**：`references/x-cli.clispec.yaml`

---

## 全局

```bash
x --version     # x 0.1.5
x --help        # 子命令列表
```

**只有四个子命令**：`parse` / `emit` / `serve` / `validate`。没有 `parse-cli-spec`，也没有独立的 CliSpec 校验命令——`--cli-tools` 只在 `emit` 里被解析。

## `x parse <openapi>`

**作用**：解析 OpenAPI 并把 IR（`ApiSpec`）以 pretty JSON 打印到 stdout。**纯 debug 用**，不写文件。

```bash
x parse examples/petstore.yaml
x parse examples/superset.json | head -100
```

输出形状（节选）：

```json
{
  "title": "Pet Store",
  "version": "1.0.0",
  "base_url": "https://petstore.example.com/v1",
  "domains": [{"name": "pet", "description": "..."}],
  "endpoints": {
    "pet__get__pets_petId": {
      "id": "pet__get__pets_petId",
      "domain": "pet",
      "method": "get",
      "path": "/pets/{petId}",
      "params": [],
      "request_body": null,
      "responses": []
    }
  }
}
```

## `x emit <openapi> --out DIR`

**作用**：把 OpenAPI 转成 skill 目录。这是**最常用的命令**。

```bash
x emit <file> --out <dir>                                          # markdown（默认）
x emit <file> --out <dir> --workflow <wf.yaml>                     # 带 workflow
x emit <file> --out <dir> --workflow wf1.yaml --workflow wf2.yaml  # 多个 workflow
x emit <file> --out <dir> --format anthropic                       # Claude / Anthropic 风格
x emit <file> --out <dir> --format openai                          # OpenAI function calling
x emit <file> --out <dir> --format mcp                             # MCP 协议
x emit <file> --out <dir> --format mcp --cli-tools <yaml>          # MCP + CLI 工具
x emit <file> --out <dir> --workflow <wf.yaml> --allow-exec        # workflow 里有 command 步骤
x emit <file> --out <dir> --cluster --cluster-max 20               # 顺手推断组合草稿
```

### Flag

| Flag | 必填 | 多次 | 说明 |
|---|---|---|---|
| `<openapi>`（位置参数）| 是 | 否 | OpenAPI 文件（yaml / json）。**没有"纯 CLI 不要 OpenAPI"这条路** |
| `--out <DIR>` / `-o` | 是 | 否 | 输出目录 |
| `--workflow <FILE>` | 否 | 是 | workflow.yaml，可重复 |
| `--cli-tools <FILE>` | 否 | 否 | CliSpec YAML（**不是** `--cli-spec`）|
| `--format <FMT>` | 否 | 否 | `markdown`（默认）/ `anthropic` / `openai` / `mcp`，**一次只出一种** |
| `--allow-exec` | 否 | 否 | 允许 workflow 含本地进程步骤（`command`）。**默认拒绝** |
| `--cluster` | 否 | 否 | 从 spec 推断「创建→回读」组合，草稿写到 `workflows/_candidates/` |
| `--cluster-max <N>` | 否 | 否 | 草稿数量上限，默认 **20** |

### 四种格式的产物

| 值 | 产物 | 给谁用 |
|---|---|---|
| `markdown`（默认）| `SKILL.md` + `endpoints/<id>.md`（每接口一份）+ `workflows/*.md` + `workflows/*.yaml`（有 workflow 时）+ `auth.example.yaml` + `.gitignore` | 人读 / agent 参考 / 通用 |
| `anthropic` | 单 `SKILL.md`（含 frontmatter `name` + `description`）+ `auth.example.yaml` | Claude Code / Anthropic API |
| `openai` | 单 `functions.json`（`{"tools": [...]}`）| OpenAI function calling |
| `mcp` | `mcp-tools.json` + `mcp-server.json` + `workflows/*.yaml` + `.x-cli/cli.json`（有 CLI 工具时）| MCP 协议客户端 |

**任何 format 都会写出 `.x-cli/ir.json`**——`x serve` 跑 workflow 时要读它。

### emit 的执行顺序（决定报错时机）

`emit` 依次做这些事，**任何一步失败都会中止**（前面的副作用不会回滚）：

1. 解析 OpenAPI（失败 → `parse openapi`）
2. **创建 `--out` 目录**（这一步在它之前，所以即使后面失败，目录也已经被建出来了，可能是空的）
3. 逐个解析 `--workflow`，并检查引用的 endpoint 是否存在
4. 跨 workflow 嵌套校验（存在性 / 环 / 深度 ≤ 8）
5. `--allow-exec` 闸门：有 `command` 步骤但没加这个 flag → 直接拒
6. `--cluster`：推断候选草稿，写 `workflows/_candidates/`
7. 解析 `--cli-tools`（坏 CliSpec 在这里才报错）
8. 选 emitter 渲染产物
9. 写 `.x-cli/ir.json`（+ `.x-cli/cli.json`）

### 进度输出

成功时（stdout）：

```
✓ 解析 N 个接口、M 个工作流，格式 FMT 写入 <DIR>
```

有 CLI 工具时中间会多一段「、K 个 CLI 工具」。N = `ApiSpec.endpoints.len()`，M = workflow 文件数（**业务域数不在这里**）。

### workflow 引用校验

emit 时如果 workflow 引用了不存在的 `endpoint`，**会 bail**（exit 1，stderr 报错）：

```
Error: workflow `买宠物并查询订单` 引用了不存在的 endpoint `pet__post__pets_typo`
```

进程步骤（`command`）没有 `--allow-exec` 时的报错：

```
Error: workflow `xxx` 含本地进程步骤（command）。这类步骤可在运行 skill 的机器上执行任意命令，需显式加 --allow-exec 才会生成
```

## `x validate --workflow FILE --openapi FILE`

**作用**：验证 workflow.yaml 语法和与 OpenAPI 的对齐。**agent 写完 workflow 后必跑这个**（它不需要起服务，是唯一的离线验证手段）。

```bash
x validate --workflow workflow.yaml --openapi openapi.yaml
```

两个 flag 都是必填。

### 验证内容

| 检查项 | 错误示例 |
|---|---|
| YAML / 字段语法 | `steps[0]: missing field name` |
| 步骤名唯一 | 两个 step 都叫 `step1` |
| 动作三选一 | 同一步骤同时写了 `endpoint` 和 `command`；`command` 步骤带了 `inputs` |
| `endpoint` id 存在 | 引用 `nonexistent__get__/api` |
| `$input.xxx` 已定义 | 引用 `missing_input` 但 inputs 里没有（覆盖 path/query/headers/body）|
| `$steps.xxx` 已定义 | 引用不存在的 step（含 `command` 数组里的引用）|
| `outputs` 引用存在 | `outputs.k` 引用未定义的步骤 |
| `when` 文法与引用 | 写了 `a && b`；引用了未定义的步骤 |
| `retry` 范围 | `attempts` 不在 `1..=10`；`backoff_ms > 60000` |
| 无自依赖 | `depends_on: [self]` |
| 无环依赖 | A→B→C→A |

**注意**：`validate` 一次只校验一个 workflow 文件，**不做跨 workflow 的嵌套校验**（那张检查在 `emit` 的 `validate_workflows` 里）。嵌套引用的名字写错，要到 emit 才报。

### 成功输出

```
✓ workflow 验证通过
  - 步骤: 2
  - 引用 endpoint: 2
  - 本地进程步骤: 1          # 只在有 command 步骤时打印
  - inputs: petName, petId
```

### 失败输出

```
Error: validate workflow

Caused by:
    IR 不合法: step `step1` 引用了不存在的 endpoint `nonexistent__get__/api`
    可用 endpoint: ["pet__get__pets", "pet__get__pets_petId", ...]
```

## `x serve --skill DIR`

**作用**：从 skill 目录启动服务。**agent 调的就是这个**。

### 三种传输

| 启动方式 | 协议 | 路由 / 通道 | 客户端怎么连 |
|---|---|---|---|
| `x serve --skill DIR` | 自定义 JSON-RPC | stdio，每行一条消息 | 写一行 JSON + 换行到 stdin |
| `x serve --skill DIR --mcp` | MCP | stdio | MCP 客户端 |
| `x serve --skill DIR --http 127.0.0.1:18080` | MCP | `POST /mcp`，**无 SSE、无会话管理** | HTTP 客户端 |

`--http` **隐含 `--mcp`**。当前不支持 SSE 流式响应：长任务会一直占着那个请求直到完成。

```bash
x serve --skill ./generated/petstore-skill
x serve --skill ./generated/petstore-skill --mcp
x serve --skill ./generated/petstore-skill --http 127.0.0.1:18080
x serve --skill ./generated/petstore-skill --base-url https://api.real.com
x serve --skill ./generated/petstore-skill --auth-bearer "$TOKEN"
x serve --skill ./generated/petstore-skill \
    --auth-header "X-API-Key=xxx" \
    --auth-header "X-Tenant=acme"
x serve --skill ./generated/petstore-skill --allow-exec    # workflow 含 command 步骤时必须
```

### Flag

| Flag | 多次 | 说明 |
|---|---|---|
| `--skill <DIR>` | 否 | skill 目录（必须含 `.x-cli/ir.json`）|
| `--mcp` | 否 | 走 MCP 协议（而非自定义 JSON-RPC）|
| `--http <ADDR>` | 否 | MCP over HTTP 监听地址，如 `127.0.0.1:18080`；隐含 `--mcp` |
| `--base-url <URL>` | 否 | 覆盖 IR 里的 base URL（`servers[0].url`）|
| `--auth-bearer <TOKEN>` | 是 | 自动加 `Authorization: Bearer <TOKEN>` |
| `--auth-header <KEY=VALUE>` | 是 | 加自定义 header |
| `--allow-exec` | 否 | 允许执行 workflow 里的本地进程步骤。**默认拒绝** |

鉴权优先级：`<skill>/auth.yaml` > CLI flag > 无 auth。

### 启动输出

```text
✓ 加载 2 个工作流                    # 有 workflow 时
✓ 加载 3 个 CLI 工具                 # 有 CliSpec 时
✓ 从 auth.yaml 加载 session 配置     # 有 auth.yaml 时
```

**这些消息走 stdout，不是 stderr**。用管道读 stdout 时它们会和响应混在一起，**先过滤掉非 `{` 开头的行**，或先发一个 `ping` 当探针。

### 关闭 stdin = 退出（stdio 传输）

serve 是 blocking 的；EOF on stdin 触发退出。**写完一个请求必须带换行**，否则不会被处理。

**Windows 的坑**：PowerShell 7 的 `$OutputEncoding` 若带 UTF-8 BOM，`'{...}' | x serve` 会让 x 收到 BOM 并回 `-32700 ... column 1`。修法：

```powershell
$OutputEncoding = [System.Text.UTF8Encoding]::new($false)
'{"jsonrpc":"2.0","id":1,"method":"ping"}' | x serve --skill .\generated\petstore-skill
```

bash / zsh 没有这个问题。**更稳的验证方式是 `--http`**，完全不碰 stdin 管道。

## 调 API vs curl（核心决策）

**用 x 调 API** 的场景（占 80%）：

- 调有 OpenAPI 文档的后端（schema 校验 + auth 注入 + 错误结构化）
- 需要 `workflow.run` 多步串联
- 调 Superset / GitLab / 自建网关这种有 JWT / API Key 的后端

**用 curl** 的场景（占 20%）：

- 不是 OpenAPI 后端（自己写 HTTP / 临时测试）
- 需要流式（chunked transfer / SSE / WebSocket）
- meta-skill / 业务 skill 都没装 + 临时应急

**不要**用 curl 调有 OpenAPI 的后端 —— 失去 schema 校验 + auth 注入 + 错误结构化。

## 自定义 JSON-RPC 协议（默认通道）

每行一条 JSON 请求，每行一条 JSON 响应。**方法只有三个**：

| Method | Params | 用途 |
|---|---|---|
| `ping` | — | 心跳，返回 `{"pong": true}` |
| `call` | `{ endpoint_id, path_params, query, headers, body }` | 调单个 endpoint |
| `workflow.run` | `{ workflow, inputs }` | 跑一个 workflow |

**这个通道没有 `tools/list`**——它属于 MCP。发错方法会收到 `-32700`（serde 报 unknown variant），不是 `-32601`。

### `call` 示例

```json
{"jsonrpc":"2.0","id":1,"method":"call","params":{
  "endpoint_id":"pet__get__pets_petId",
  "path_params":{"petId":"123"},
  "query":{},
  "headers":{},
  "body":null
}}
```

成功：

```json
{"jsonrpc":"2.0","id":1,"result":{
  "status":200,
  "headers":{"content-type":"application/json"},
  "body":{}
}}
```

### `workflow.run` 示例

```json
{"jsonrpc":"2.0","id":1,"method":"workflow.run","params":{
  "workflow":"买宠物并查询订单",
  "inputs":{"petName":"fluffy"}
}}
```

成功：

```json
{"jsonrpc":"2.0","id":1,"result":{
  "status":"ok",
  "steps":[
    {"name":"create_pet","kind":"http","endpoint":"pet__post__pets","status":201,"body":{},"failed":false,"skipped":false,"attempts":1},
    {"name":"get_pet","kind":"http","endpoint":"pet__get__pets_petId","status":200,"body":{},"failed":false,"skipped":false,"attempts":1}
  ],
  "outputs":{}
}}
```

`steps[]` 里每项都可能带 `exit_code` / `stdout` / `stderr`（进程步骤）、`skipped`（`when` 为假或被依赖跳过）、`attempts`（重试次数）。**被跳过的步骤也在这份列表里**——不会被隐藏。

`outputs` 的语义：

- workflow 里写了 `outputs:` → 按投影返回。**来源步骤被跳过时该键直接省略**（宁可少给一个键，也不给半真半假的值）
- 没写 `outputs:` → 沿用历史行为：最后一步的 `body`（进程步骤则是它的 json 输出）

失败响应（step 失败）：

```json
{"jsonrpc":"2.0","id":1,"error":{
  "code":-32011,
  "message":"step `create_pet` HTTP failed: ...",
  "data":{"step":"create_pet","endpoint":"pet__post__pets","status":500,"body":{},"steps":[]}
}}
```

`error.data` 是**超集**：HTTP 步骤仍带 `status` / `body`，并追加 `steps`（已完成步骤明细）。旧客户端不用改。

## MCP 协议（`--mcp` / `--http`）

### 方法

| MCP Method | 用途 | x-cli 映射 |
|---|---|---|
| `initialize` | 握手 | 返回 server info（`x-cli`）+ tool 支持声明 |
| `notifications/initialized` | 客户端通知（无响应）| 接受后标记为已初始化 |
| `tools/list` | 获取可用工具 | workflow + endpoint 透传 + CLI 工具 |
| `tools/call` | 调用某个工具 | 路由到 workflow.run / HTTP call / CLI 子进程 |

### tool 命名（**不是** `endpoint.id`）

| 来源 | 命名规则 | 示例 |
|---|---|---|
| workflow | workflow 的 `name`，**无前缀** | `买宠物并查询订单` |
| endpoint 透传 | `summary` → `operation_id` → `endpoint.id`，取第一个非空 | `pet__get__pets_petId`（该 spec 没有 summary / operationId 时）|
| CLI tool | `CliTool.name`（用户定义）| `kubectl_get_pods` |

**没有 `workflow.<name>` 这种前缀**。tool 名就是 ABI——改了等于破坏调用方。

### `tools/list`（支持过滤与分页）

参数全部可选，**不传时必须表现与"返回全部"一致**（不默认切页，否则不跟随 `nextCursor` 的客户端会丢工具）：

```json
{"jsonrpc":"2.0","id":1,"method":"tools/list","params":{
  "filters":{"query":"pet","kind":"workflow","domain":"pet"},
  "pageSize":20
}}
```

| 参数 | 说明 |
|---|---|
| `filters.query` | 在 tool 名 + description 里做**小写子串**匹配 |
| `filters.kind` | `workflow` / `endpoint`（自动透传）/ `cli` |
| `filters.domain` | 只对 `kind: endpoint` 有意义（来自 endpoint 的 domain）|
| `pageSize` | 每页条数，**clamp 到 1..=200**；不传 = 全部返回且**不带** `nextCursor` |
| `cursor` | 上一页响应里的 `nextCursor`（不透明字符串，当前实现是偏移量）；非法 cursor → `-32602` |

### `tools/list` 响应示例

```json
{
  "jsonrpc": "2.0",
  "id": 1,
  "result": {
    "tools": [
      {
        "name": "买宠物并查询订单",
        "description": "创建宠物然后查订单",
        "inputSchema": {
          "type": "object",
          "properties": {"petName": {"type": "string", "description": "宠物名字"}},
          "required": ["petName"]
        }
      }
    ]
  }
}
```

### `tools/call`

```json
{"jsonrpc":"2.0","id":2,"method":"tools/call","params":{
  "name":"买宠物并查询订单",
  "arguments":{"petName":"fluffy"}
}}
```

成功响应的 `content` 是 MCP 标准的 text part，文本里是 **pretty JSON 字符串**（agent 要再解一层）：

```json
{"jsonrpc":"2.0","id":2,"result":{
  "content":[{"type":"text","text":"{\n  \"status\": \"ok\",\n ...\n}"}],
  "isError":false
}}
```

**失败不走 `isError: true`，而是走 JSON-RPC error**，且统一是 `-32002`：

```json
{"jsonrpc":"2.0","id":2,"error":{"code":-32002,"message":"Tool execution failed: tool not found: xxx"}}
```

即：**tool 名拼错也报 `-32002`**（不是 `-32001`），只能靠 message 里的 `tool not found:` 区分。这是当前实现的既有行为，先按它排查。

## 错误码速查

定义在 `crates/x-cli-core/src/protocol.rs::error_code`，**数值是 ABI，不要改**。

| 码 | 含义 |
|---|---|
| `-32700` | JSON 解析错误（含"方法名不是合法 variant"）|
| `-32600` | 无效的 JSON-RPC 请求 |
| `-32601` | Method 不存在 |
| `-32602` | 参数不合法（含非法 cursor）|
| `-32603` | 内部错误 |
| `-32001` | endpoint 不存在（自定义通道 `call` 的 `endpoint_id` 拼错）|
| `-32002` | HTTP 调用失败（连接 / 超时 / DNS）；**MCP 通道下所有 tool 失败都归到这里**，原始码在 message 前缀里 |
| `-32003` | 认证失败 |
| `-32010` | workflow 不存在 |
| `-32011` | workflow 步骤执行失败（自定义通道）|
| `-32012` | workflow 输入参数校验失败 |

**两个通道的错误码不完全对齐**：自定义 JSON-RPC 会把 `-32010` / `-32011` / `-32012` 原样透出；MCP 的 `tools/call` 把它们压成 `-32002`，真实码只出现在 `message` 里（`Tool execution failed: -32011: ...`）。按码分流时注意这一点。

完整排错见 `troubleshooting.md`。
