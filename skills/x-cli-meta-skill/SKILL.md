---
name: x-cli-meta-skill
description: >-
  用 x-cli（命令 `x`）把后端 OpenAPI 规格或命令行工具包装成 agent 可加载的业务 skill / MCP server。
  触发场景（命中任一即加载）：用户给出 OpenAPI / swagger.json / swagger.yaml / 接口文档 URL，
  要求"转成 skill""做成 MCP 工具""让 agent 能调这个后端"；用户给出 kubectl / rsql / mc / gh 等
  CLI 的文档，要求"让 agent 能调这个 CLI"；用户想用 x-cli 写 workflow，把多个接口或命令编排成一个
  业务能力；用户提到 x emit / x serve / x validate / CliSpec / workflow.yaml / mcp-tools.json；
  已有的业务 skill 需要随源文档变更重新生成。本 skill 教 agent 分析后端语义、划分业务域、
  设计 workflow 编排、编写 CliSpec，最后打包成业务 skill。x 是打包工具，不做业务分析——
  业务抽象必须由 agent 完成。不适用于：x-cli 自身的源码开发（看仓库的 AGENTS.md / ARCHITECTURE.md）；
  只是发一个普通 HTTP 请求（curl 足够）。
---

# x-cli skill factory

> 这个 skill 不是调业务后端的，是**教 agent 造业务 skill + 设计业务抽象**的。
> agent 接到"把 OpenAPI / CLI 转成 skill"的请求时，加载这个。

---

## 两层架构速览

```
Layer 1（分析构建层）──── 你 + 这个 meta-skill
│
├── 用户提供 OpenAPI / CLI 文档
├── 你分析文档，理解业务语义
├── 你设计 domain 划分、workflow 编排
├── 你写 workflow.yaml / CliSpec YAML
├── 你用 x emit 打包 → 产出业务 skill 目录
│
                ▼
Layer 2（运行层）────── 业务用户 + 业务 skill
│
├── 加载业务 skill
├── x serve 启动 MCP 服务
├── 通过 MCP 调业务工具完成目标
```

**你在这里扮演 Layer 1 的角色**——分析业务、设计抽象、用 x 打包。

---

## 第一步：装 binary

```bash
npm install -g @myg133/x-cli
```

验证：

```bash
x --version
```

---

## 第一步半：了解 x-cli 的能力（CliSpec）

x-cli 提供了完整的命令定义（CliSpec），位于 `references/x-cli.clispec.yaml`（纯英文，YAML 格式）。

这个 CliSpec 描述了 x-cli 的所有子命令和参数，Agent 可以：

1. **加载 CliSpec** — 了解 x-cli 能做什么
2. **引用 CliSpec** — 在生成业务 skill 时，知道 x-cli 提供哪些命令
3. **用 MCP 方式调用 x-cli** — 通过 MCP protocol 调 x-cli 的命令

**x-cli CliSpec 核心命令**：

| 命令 | 用途 |
|---|---|
| `x_parse` | 解析 OpenAPI，打印 IR（debug） |
| `x_emit` | 生成业务 skill |
| `x_validate` | 验证 workflow 语法 |
| `x_serve` | 启动 MCP 服务 |

---

## 第二步：理解两种源（OpenAPI / CLI）是平等的

**OpenAPI 和 CLI 工具是平行的一等公民**，走完全相同的两层逻辑。区别只是源不同，你的分析方式不同，但到 workflow 抽象和 `x emit` 打包的流程是一样的。

```
源类型         │ 你分析什么                     │ 产出物
────────────────┼────────────────────────────────┼──────────────────────
OpenAPI 规范    │ domain、endpoint、参数、响应    │ IR 自动解析
CLI 工具文档    │ 命令、子命令、flag、位置参数    │ 你写 CliSpec YAML
```

无论是 OpenAPI 还是 CLI，最终都汇入同一个 workflow 抽象：

```
OpenAPI endpoint ──┐
                   ├──► workflow.yaml（业务编排）──► x emit ──► 业务 skill
CLI 工具命令 ──────┘
```

---

## 第三步：分析源，理解业务

### 3.1 如果是 OpenAPI

```bash
x parse <openapi.yaml>
```

IR 告诉你有 domain、endpoint、参数、响应。

### 3.2 如果是 CLI 工具

CLI 工具没有 OpenAPI 规范。你需要**阅读工具文档**，然后写 CliSpec YAML。

CliSpec YAML 的格式：

```yaml
tools:
  - name: 查询数据库
    description: 用 SQL 查询数据库
    command: rsql
    subcommand: ["query"]
    args:
      - name: sql
        description: SQL 查询语句
        flag: --sql
        required: true
      - name: format
        description: 输出格式（json / csv）
        flag: --format
        default: json
      - name: db
        description: 数据库连接串
        flag: --db
        required: true
    output: json

  - name: 上传到对象存储
    description: 上传文件到 minio 对象存储
    command: mc
    subcommand: ["cp"]
    args:
      - name: source
        description: 源文件路径
        position: 0
        required: true
      - name: target
        description: 目标路径（bucket/prefix）
        position: 1
        required: true
      - name: recursive
        description: 递归上传
        flag: --recursive
    output: text
```

`x` **没有**独立的 CliSpec 校验子命令（只有 `parse` / `emit` / `serve` / `validate`）。`--cli-tools` 只在 `emit` 里被解析。想单独验证格式，拿一份 OpenAPI 跑一次 emit 即可——CliSpec 解析失败会在写出任何 skill 文件前中止（`--out` 目录会被创建出来，可能是空的）：

```bash
x emit <openapi.yaml> --out ./generated/_cli_check --cli-tools <cli-spec.yaml>
```

### 3.3 识别业务域

无论 OpenAPI 还是 CLI，都要理解业务域：

| 业务域 | OpenAPI 实现 | CLI 实现 |
|---|---|---|
| 用户调用统计 | `GET /api/stats/users` | `rsql query --sql "SELECT ..."` |
| 保存到对象存储 | `PUT /api/storage/upload` | `mc cp stats.json minio/bucket/` |

---

## 第四步：使用模板生成业务 Skill

用 `templates/business-skill.yaml` 模板来组织生成的 skill 信息。

### 模板结构

```yaml
# 元信息
meta:
  name: "{{ skill-name }}"
  description: "{{ 描述 }}"
  author: "FDE Agent"
  version: "0.1.0"

# 源定义
sources:
  openapi:
    path: "{{ path/to/openapi.yaml }}"
  cli_spec:
    path: "{{ path/to/cli-tools.yaml }}"

# 业务域
domains:
  - name: "{{ domain-name }}"
    description: "{{ 业务域描述 }}"
    endpoints:
      - endpoint_id: "{{ domain__get__/api/path }}"
        usage: "{{ 这个接口怎么用 }}"

# Workflow 定义
workflows:
  - name: "{{ workflow-name }}"
    description: |
      {{ 多行业务描述 }}
    inputs:
      - name: "{{ input-name }}"
        type: string
        required: true
    steps:
      - name: "{{ step-name }}"
        endpoint: "{{ endpoint_id }}"
        depends_on: ["{{ 上一步 }}"]
        inputs:
          body:
            field: "$input.input_name"
```

### 使用步骤

1. **复制模板**
   ```bash
   cp templates/business-skill.yaml ./generated/my-skill.yaml
   ```

2. **填充信息**
   - 填 `meta` 元信息
   - 填 `sources` 源路径
   - 填 `domains` 业务域（用 `x_parse` 看有哪些 endpoint）
   - 填 `workflows` 工作流（用 `x_validate` 验证）

3. **参考示例**
   - `templates/example-leave-request.yaml` — 完整的请假申请示例

### 模板路径

- 主模板：`templates/business-skill.yaml`
- 使用示例：`templates/example-leave-request.yaml`

---

## 第五步：设计业务编排（workflow）

这是**业务抽象的核心**。workflow 把多个步骤串成一个业务操作，对外只暴露**一个 tool**。

### 5.0 三种步骤动作（每个步骤只能用一种）

| 动作 | 字段 | 用途 |
|---|---|---|
| HTTP | `endpoint` + `inputs` | 调 OpenAPI 接口 |
| 进程 | `command`（**参数数组**）+ `cwd` / `env` / `timeout_secs` | 跑本机命令、`ssh`、`kubectl` |
| 嵌套 | `workflow` + `with` | 调用另一个已写好的 workflow |

写之前牢记三条硬规则：

1. **步骤名是 `name`，不是 `id`**
2. **HTTP 输入写在 `inputs.{path_params|query|headers|body}`，不是 `input`**
3. **进程步骤是 `command: ["程序", "参数", …]` 数组，不是 `cli: 某个名字`**

### 5.1 基础：OpenAPI 多步编排

```yaml
name: 买宠物并查询订单          # 这个名字就是 tool 名，也是对外 ABI
description: 创建宠物，再用返回的 id 回读详情
inputs:
  - name: petName
    type: string
    default: "fluffy"
steps:
  - name: create
    endpoint: pet__post__pets
    inputs:
      body:
        name: "$input.petName"
  - name: read
    depends_on: [create]
    endpoint: pet__get__pets_petId
    inputs:
      path_params:
        petId: "$steps.create.response.body.id"
outputs:
  pet_id: "$steps.create.response.body.id"
  pet_name: "$steps.read.response.body.name"
```

引用语法三种：

| 写法 | 含义 |
|---|---|
| `$input.xxx` | workflow 的外部输入 |
| `$steps.<name>.response.body.<path>` | 上一步 HTTP 响应的字段 |
| 其他字符串 | 静态值 |

列表也能取：`$steps.<name>.response.body.0.id`（数组用数字下标）。

**引用必须占满整个字符串——没有模板插值**。这是最隐蔽的坑：写错了不报错，运行时把字面量原样发出去。

```yaml
headers:
  Authorization: "Bearer $steps.login.response.body.access_token"   # ❌ 真的会发 "Bearer $steps.login..."
  Authorization: "$steps.login.response.body.access_token"          # ✅ 但少了 Bearer 前缀
```

要带前缀的 `Authorization`，**不要**在 header 里拼——用 serve 的 `--auth-bearer`、`auth.yaml`，或改成 `command: ["curl", …]` 进程步骤。

**字段类型限制（最容易踩的一脚）**：`inputs` 下的 `path_params` / `query` / `headers` / `body` 四个都是 **`string → string` 的扁平 map**。所以——

| 你想写 | 能不能 | 正确写法 |
|---|---|---|
| `body: { name: "$input.petName" }` | ✅ | 值可以是引用，运行时替换成真实值（**引用会保留原始类型**：输入是数字就是数字）|
| `body: { age: 3 }` | ⚠️ 能过校验但会变字符串 | 字面量一律按字符串发出去（`"age": "3"`）。后端要真数字就改成 `age: "$input.age"` |
| `body: { tags: [a, b] }` | ❌ 数组不支持 | 拆成 `tags_0` / `tags_1` 字段，或改用 `command` 步骤自己拼 JSON |
| `body: "$steps.a.response.body"` | ❌ 值必须是 map | `body: { 字段: "$steps.a.response.body" }`（整包转发只能塞进一个字段名）|

**body 里放一个引用，整包就在那个字段上**——不能"把上游 body 铺平到本地 body"。要真做整包转发，用进程步骤（`command: ["curl", …]`）。

### 5.2 进程步骤：把本机命令纳入编排

```yaml
steps:
  - name: check
    command: ["which", "vllm"]        # 数组，不经过 shell
    allow_failure: true               # 失败不终止，交给下一步判断
  - name: install
    when: "$steps.check.exec.exit_code != 0"
    command: ["pip", "install", "vllm"]
    timeout_secs: 600
```

- 进程步骤**不能**写 `inputs`；参数里直接用 `$input.x` / `$steps.<n>.…`
- 输出信封：`$steps.<n>.exec.{exit_code,stdout,stderr}`，stdout 是 JSON 时还能用 `.exec.json.<path>`
- 需要远程执行就写 `["ssh", "host", "…"]`——x-cli 不区分本地/远程，只按数组执行
- **`x emit` 与 `x serve` 都必须显式加 `--allow-exec`**，否则拒绝。这是安全闸门，别绕过

### 5.3 混合：HTTP + 进程在同一个 tool 里

```yaml
name: 取数并落盘
steps:
  - name: fetch
    endpoint: stats__get__api_stats_daily
    inputs:
      query:
        date: "$input.date"
  - name: save
    depends_on: [fetch]
    command: ["sh", "-c", "cat > /tmp/stats.json"]
    # 更稳妥的做法是传参数给一个脚本，而不是拼 shell 字符串
outputs:
  saved_to: "/tmp/stats.json"
  rows: "$steps.fetch.response.body.rows"
```

### 5.4 嵌套：把已验证的小能力组合起来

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
- 子层输出在 `$steps.<n>.workflow.outputs.<field>`
- 引用不存在 / 成环 / 超过 8 层，**emit 阶段**就会拒绝
- 嵌套步骤失败不会自动重试（子流程内部可能已有 retry）

### 5.5 条件与重试

```yaml
steps:
  - name: call
    endpoint: pet__get__pets
    when: "$input.mode == 'fast'"     # 为假 → 跳过，依赖它的步骤也跳过
    retry:
      attempts: 3                     # 含首次，1..=10
      backoff_ms: 500                 # 线性退避，单次上限 60s
```

`when` 文法只有 `<引用> <比较符> <字面量>`，比较符 `== != > < >= <=`。
**没有** `&&` / `||` / 括号 / 函数——条件复杂就拆成独立步骤，用 `allow_failure` + 退出码判断。

只重试**值得重试**的失败：HTTP 5xx / 传输错误 / 非零退出码。**4xx 不重试**（请求本身有问题）。

### 5.6 输入输出：别让 agent 猜

```yaml
inputs:
  - name: mode
    type: string
    enum: ["fast", "slow"]        # 进 MCP inputSchema
    required: true                 # 不写时：有 default 就非必填
  - name: note
    type: string
    schema: { maxLength: 20 }      # 原样并入 property
outputs:
  the_id: "$steps.create.response.body.id"
```

- 不写 `outputs` → 返回"最后一步 body"（容易让 agent 猜错）
- **多步流程建议总是写 `outputs`**，把 agent 真正需要的字段挑出来

### 5.7 配置差异化（不同用户不同配置）

**CLI 工具的参数（DB 连接串、minio endpoint）是运行时传入的**，不要写死在 workflow 里：

```yaml
inputs:
  - name: db_connection
    type: string
  - name: bucket
    type: string
steps:
  - name: query
    command: ["rsql", "--db", "$input.db_connection", "--sql", "SELECT 1"]
```

同一个业务 skill，不同用户传不同 `$input.*` 即可。

## 第六步：验证 workflow（必做）

写完 workflow.yaml 后，**必须用 `x validate` 验证语法和与 OpenAPI 的对齐**：

```bash
x validate --workflow <workflow.yaml> --openapi <openapi.yaml>
```

### 验证内容

| 检查项 | 如果失败 |
|---|---|
| endpoint id 存在 | 报告可用 id 列表 |
| `$input.xxx` 已定义 | 报告已定义的 inputs |
| 无环依赖 | 报告 cycle 位置 |
| 步骤名唯一 | 报告重复的步骤名 |

**示例**：引用不存在的 endpoint 时会报错：

```
Error: validate workflow

Caused by:
    IR 不合法: step `step1` 引用了不存在的 endpoint `nonexistent__get__/api`
    可用 endpoint: ["pet__get__pets", "pet__get__pets_petId", ...]
```

**不要跳过这一步**。有语法错误时直接 emit 会失败，但提前 validate 能让你更早发现并修正。

## 第七步：打包成业务 skill

分析完业务、写好 workflow 和 CliSpec 后，用 `x emit` 打包：

```bash
# 基础：OpenAPI + workflow（默认输出 markdown 格式）
x emit <openapi.yaml> --out ./generated/<name>-skill \
    --workflow <workflow.yaml>

# 加 CLI 工具（flag 是 --cli-tools，注意不是 --cli-spec）
x emit <openapi.yaml> --out ./generated/<name>-skill \
    --workflow <workflow.yaml> \
    --cli-tools <cli-tools.yaml>

# 生成 MCP 格式（mcp-tools.json + mcp-server.json）
x emit <openapi.yaml> --out ./generated/<name>-skill \
    --workflow <workflow.yaml> \
    --format mcp

# workflow 里有 command 步骤 → 必须加 --allow-exec，否则拒绝
x emit <openapi.yaml> --out ./generated/<name>-skill \
    --workflow <workflow.yaml> \
    --allow-exec

# 让 emit 顺手推断「创建→回读」组合，产出草稿到 workflows/_candidates/
x emit <openapi.yaml> --out ./generated/<name>-skill --cluster
```

**一次只出一种格式**，要多种就分别 emit 到不同目录。`--format` 取值：`markdown`（默认）/ `anthropic` / `openai` / `mcp`。

> 注意：`x emit` 的 `<openapi>` 是**必填位置参数**。纯 CLI、没有 OpenAPI 的场景目前还得给一份极简 spec（至少一个 endpoint 占位）。

`x emit` 做的事：
- 解析 OpenAPI 生成 IR
- 读取 CliSpec 嵌入 IR
- 把 workflow 嵌入 IR
- 渲染 SKILL.md（业务 skill 入口）
- 生成 mcp-tools.json（MCP 工具定义）
- 输出 `.x-cli/ir.json`（serve 加载用）

**它不做的事**（需要你来做）：
- ❌ 不会分析业务域——你来做
- ❌ 不会写 workflow——你来做
- ❌ 不会写 CliSpec（CLI 没有规范，需要你读文档后写）——你来做
- ❌ 不会设计业务抽象——你来做
- ❌ 不会理解业务语义——你来做

---

## 第八步：验证生成的 skill

打包后，验证业务 skill 是否可用。**按这个顺序**，遇到问题再往下走：

```bash
# ① 看产物（SKILL.md 是业务 skill 入口，endpoints/ 每接口一份）
ls ./generated/<name>-skill

# ② 起服务验证（推荐：MCP over HTTP，不碰 stdin 管道，跨平台一致）
x serve --skill ./generated/<name>-skill --http 127.0.0.1:18080
# 另开一个终端：
curl -s -X POST http://127.0.0.1:18080/mcp -H 'Content-Type: application/json' \
  -d '{"jsonrpc":"2.0","id":1,"method":"tools/list"}'
# PowerShell：
# Invoke-RestMethod -Uri 'http://127.0.0.1:18080/mcp' -Method Post `
#   -ContentType 'application/json' -Body '{"jsonrpc":"2.0","id":1,"method":"tools/list"}'

# ③ 真跑一个 workflow（MCP 通道：tool 名就是 workflow 名）
curl -s -X POST http://127.0.0.1:18080/mcp -H 'Content-Type: application/json' \
  -d '{"jsonrpc":"2.0","id":2,"method":"tools/call",
       "params":{"name":"买宠物并查询订单","arguments":{"petName":"fluffy"}}}'
```

**注意协议分层**——两种通道的 method 名字不一样，混用会得到 `-32601` / `-32700`：

| 通道 | 启动方式 | 可用 method |
|---|---|---|
| 自定义 JSON-RPC | `x serve --skill DIR` | `ping` / `call` / `workflow.run` —— **没有 `tools/list`** |
| MCP | `x serve --skill DIR --mcp`（或 `--http ADDR`，隐含 `--mcp`）| `initialize` / `tools/list` / `tools/call` |

`--http` 只支持 `POST /mcp`，**没有 SSE 流式**：长 workflow 会一直占着那个请求直到完成。

### stdio 通道的坑（Windows）

`echo '{...}' | x serve ...` 在 bash / zsh 下没问题。**PowerShell 7 下可能默认给管道喂 UTF-8 BOM**，x 收到 BOM 会直接回 `-32700 Parse error ... column 1`。修法二选一：

```powershell
# ① 关掉 BOM
$OutputEncoding = [System.Text.UTF8Encoding]::new($false)
'{"jsonrpc":"2.0","id":1,"method":"ping"}' | x serve --skill .\generated\<name>-skill

# ② 干脆用 --http（见上）
```

```bash
# bash / zsh：stdio 下 ping 通了再跑 workflow
echo '{"jsonrpc":"2.0","id":1,"method":"ping"}' | x serve --skill ./generated/<name>-skill
echo '{"jsonrpc":"2.0","id":2,"method":"workflow.run","params":{
  "workflow":"买宠物并查询订单","inputs":{"petName":"fluffy"}
}}' | x serve --skill ./generated/<name>-skill
```

CLI 类 workflow 的配置（DB 连接串、bucket）是**运行时输入**，同一个 skill 换 inputs 就能给另一个用户用：

```bash
echo '{"jsonrpc":"2.0","id":3,"method":"workflow.run","params":{
  "workflow":"统计用户调用并保存到对象存储",
  "inputs":{"db_connection":"postgres://user:pass@host:5432/db","bucket_url":"s3://my-bucket"}
}}' | x serve --skill ./generated/<name>-skill
```

---

## 第九步：交付

把生成的业务 skill 目录路径告诉用户。用户（或业务 agent）在 Layer 2 加载这个 skill 即可使用。

**不同用户使用同一个业务 skill，传入不同的配置参数即可**——DB 连接串、minio endpoint 都是运行时参数，不是写死在 skill 里的。

---

## 何时加载

匹配以下任一即加载：

- 用户提供 OpenAPI / `swagger.json` / `swagger.yaml` / 接口文档 URL，说"做 skill" / "做成 MCP 工具" / "让 agent 能调这个后端"
- 用户说"用 x-cli 处理这个 OpenAPI" / "用 x emit 打包"
- 用户提供 CLI 工具（如 `kubectl`、`rsql`、`mc`、`gh`），说"让 agent 能调这个 CLI"
- 用户说"把 rsql 和 minio-cli 串起来做一个业务单元"
- 用户要用 workflow 把多个接口 / 命令编排成一个业务能力（有前置查询、有失败重试、要链式传参）
- 用户问"怎么把后端 OpenAPI 变成 agent skill"
- 用户提到 `CliSpec` / `mcp-tools.json` / `workflow.yaml`，且目标是产出可交付的 skill
- 已有业务 skill 加载失败或源文档变了，用户说"重新生成" / "刷新一下"

**不匹配**（不要加载）：

- 用户已经有现成的业务 skill 目录（加载那个业务 skill——它自己在 Layer 2 运行）
- 用户只想跑一个**非 OpenAPI** 的 HTTP 请求（直接 curl 即可）
- 用户问 x-cli 的实现细节 / 要改 x-cli 源码（看项目根的 `AGENTS.md` / `ARCHITECTURE.md`）
- 平台不是 Windows / Linux / macOS（x-cli npm 包支持这三平台）

---

## 文件索引

按需查阅，不要一次性全读：

| 文件 | 何时读 |
|---|---|
| `references/commands.md` | 不确定某个 x 子命令的 flag / 输出格式时 |
| `references/auth-patterns.md` | 需要配置鉴权时 |
| `references/workflow-patterns.md` | **写 workflow 前必读**——语法、依赖、引用语法 |
| `references/troubleshooting.md` | 验证失败 / 401 / endpoint 找不到时 |
| `references/scope.md` | 理解两层架构和 agent 角色时 |
| `references/x-cli.clispec.yaml` | 想用 MCP 方式调 x-cli 自己，或需要结构化的命令清单时 |
| `templates/business-skill.yaml` | 第四步规划业务 skill 信息时（**规划文档，不是 x 消费的 workflow 格式**）|
| `distribution.md` | 首次拿到这个 skill 时先读——知道怎么打包、怎么分发 |
| `examples/` | 写 workflow 前看参考实现 |

---

## 关键约束

- **binary 通过 npm 装**，不是 meta-skill 自带
- **x 是打包工具，不是业务分析工具**——业务抽象需要你来设计
- **OpenAPI 和 CLI 是平行的一等公民**——用同样的 workflow 抽象
- **CLI 工具没有规范，需要你读文档后写 CliSpec YAML**
- **workflow 的配置参数是运行时传入的**——不同用户用同一个 skill，传不同配置
- **四种输出格式**（markdown / anthropic / openai / mcp），一次 emit 出一种，可多次 emit 到不同目录
- **serve 三种传输**：stdio JSON-RPC（默认）/ `--mcp`（MCP over stdio）/ `--http ADDR`（MCP over HTTP，`POST /mcp`）。stdio 下关闭 stdin = 退出
- **业务 skill 产物默认在 `generated/`**，不进 git

---

## 给 agent 的硬性提示

1. **不要直接 `x emit` 就完事**——先分析、理解业务、写 workflow 和 CliSpec，再 emit
2. **workflow 是业务抽象的核心**——把多个步骤（HTTP / 进程 / 嵌套）串成一个业务操作，对外只暴露一个 tool
3. **CLI 工具需要你写 CliSpec YAML**——没有规范，只能靠你读文档
3.5. **含 `command` 步骤的 workflow 是高危能力**——`emit` 与 `serve` 都必须显式 `--allow-exec`；没有它会被拒绝，这是有意的
3.6. **`when` 只有 `== != > < >= <=`**——想要 `&&` / `||` 就拆成两个步骤，用 `allow_failure` + 退出码表达
3.7. **多步流程要写 `outputs`**——否则 agent 拿到的是"最后一步 body"，很容易猜错
3.8. **引用必须占满整个值**——`"Bearer $steps.x.response.body.token"` 不会被替换，会原样发出去且**不报错**。校验器抓不到这种错，只能靠你写字面量时守住这条
4. **配置参数用 `$input.*` 引用**——让不同用户传入不同配置
5. **不要在 fixture 里写真实网络调用**——所有验证用本地 mock server
6. **不要改 Endpoint.id 格式**（`<Domain>__<method>__<sanitized_path>`）——已发布的 skill 全靠这个 id
7. **不要改 JSON-RPC 错误码数值**——agent 端 hardcode 了这些码
8. **不要在 workflow.yaml 里写 token / 密码**——用 `serve --auth-bearer` 启动时注入
9. **Agent 不要碰 token 生命周期**——统一由 x-cli serve 按 auth.yaml 自动管理