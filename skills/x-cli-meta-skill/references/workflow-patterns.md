# workflow.yaml 模式

> **推断来源**：`crates/x-cli-core/src/workflow.rs` 的解析逻辑 + `examples/petstore-workflow.yaml` + `examples/petstore-dag-workflow.yaml` + ARCHITECTURE "InputRef 三种" + "DAG 依赖" 段。**多步业务场景**的核心模式。

## 何时需要 workflow

**单 endpoint** 用 `call` method 就够了。**以下场景**才需要 workflow：

1. **步骤间有数据依赖** —— 步骤 B 需要步骤 A 的响应（如 create → read）
2. **多步串联替代 agent 手工串** —— agent 调一次 `workflow.run` 拿完整结果，省 3-5 次 RPC
3. **DAG 并行** —— 多步独立可并行（v0.1 顺序执行但拓扑序正确）
4. **后端登录态传递** —— 登录拿 token → 后续步骤用 token 调业务（v0.1 不直接支持，因为 token 注入在 serve 启动时；workflow 层面 token 复用要靠外部传入）

## 基础 workflow

```yaml
name: 买宠物并查询订单
description: |
  1. 创建一只宠物
  2. 用返回的 id 查宠物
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

emit：

```bash
x emit examples/petstore.yaml --out ./generated/skill \
    --workflow examples/petstore-workflow.yaml
```

agent 调：

```json
{"jsonrpc":"2.0","id":1,"method":"workflow.run","params":{
  "workflow":"买宠物并查询订单",
  "inputs":{"petName":"fluffy"}
}}
```

## InputRef 三种

```yaml
inputs:
  body:
    # 1. 引用工作流外部输入（workflow.run 的 inputs 字段）
    name: "$input.petName"

    # 2. 引用上一步响应（路径 = 响应 JSON 的字段路径，dotted 语法）
    petId: "$steps.create_pet.response.body.id"

    # 3. 静态值（其他 = 字面值）
    tag: "demo"
```

**注意**：

- **引用必须占满整个字符串**，没有模板插值。`"Bearer $steps.login.response.body.token"` 不会被替换——运行时原样当字面量发出去，而且**校验不报错**。要带前缀的 header，用 `--auth-bearer` / `auth.yaml` / 进程步骤
- `$steps.<name>.response.body.<path>` 里 `<path>` 是 JSON 字段路径，**点号分隔**
- 如果路径里某字段不存在 → step 失败，错误码 `-32011`
- 数组用数字下标：`$steps.x.response.body.users.0.id`
- **`inputs` 下的四个 map（`path_params` / `query` / `headers` / `body`）都是 `string → string`**：
  - 值是引用 → 保留原始类型（输入是数字就是数字）
  - 值是字面量 → **一律当字符串发出去**（`age: 3` 会变成 `"age": "3"`）
  - 值是数组或嵌套 map → **直接解析失败**（`invalid type: sequence, expected a string`）
- **不认识的字段会被静默忽略**：step 上的 `description`、workflow 上的 `priority` 都能过校验，但不会出现在任何产物里。别指望它们传给 agent——要影响 agent 行为，把信息写进 workflow 的 `description`（这个字段是生效的，会成为 tool 描述）

## DAG 依赖（`depends_on`）

数组顺序**默认串行**。用 `depends_on` 显式声明依赖 → 按拓扑序执行。

```yaml
name: 平行获取宠物和订单
steps:
  - name: summarize
    depends_on: [fetch_pet, fetch_order]   # 显式声明依赖
    endpoint: pet__get__pets_petId         # 每个步骤都必须有一个动作
    inputs:
      path_params:
        petId: "$steps.fetch_pet.response.body.id"
  - name: fetch_pet
    endpoint: pet__get__pets_petId
    inputs:
      path_params: { petId: "1" }
  - name: fetch_order
    endpoint: store__get__store_orders_orderId
    inputs:
      path_params: { orderId: "1" }
```

拓扑序：`fetch_pet` + `fetch_order` 同层（按数组位置，先写的先跑）→ `summarize` 在它们之后。

**v0.1 同层顺序执行**（不并发）。**v0.2 计划用 `tokio::join!` 并发**。

### 校验规则

emit 阶段会拒：

- 未知引用（`$input.xxx` 没在 `inputs` 里定义）
- 未知 step 引用（`$steps.typo`）
- 自依赖（`depends_on: [self]`）
- 环（A → B → A）

错误信息会指出哪个 workflow 哪个 step 哪个字段。

## 典型 workflow 模式（业务推断）

### 先跑 `--cluster` 拿草稿，再人工改

写 workflow 前先跑一次聚类，能省掉"从 276 个接口里找哪些有依赖关系"的活：

```bash
x emit <openapi> --out ./generated/<name> --cluster
```

产物在 `workflows/_candidates/`，每份草稿的 `description` 里写着推断理由，例如：

```
`pet__post__pets` 的 2xx 响应含字段 `id`，`pet__get__pets_petId` 的参数 `petId` 指向同一资源 `pets`
```

它只识别**创建返回 id → 查询消费 id**这一种有确定数据依赖的形状。草稿**不会生效**：

- 名字是占位的（`pets_create_and_read`），tool 名即 ABI，必须改成业务语言；
- 要移进 `workflows/`（不是 `_candidates/`）再重新 emit 才会被加载。

聚类覆盖不到的模式（比如"打标签要调 3 个接口"），仍然要你读 spec 手工写——这类业务语义推不出来。

### 模式 A：登录态后续调用

```yaml
# 注意：v0.1 workflow 拿不到 serve 启动时注入的 token 信息
# 这个模式是"假设后端 login 在 workflow 里的某个 step 完成"
name: 登录后查 dashboard
steps:
  - name: login
    endpoint: Auth__post__api_v1_login
    inputs:
      body:
        username: "$input.username"
        password: "$input.password"
  - name: list_dashboards
    endpoint: Dashboards__get__api_v1_dashboard_
    # 假设后端用 cookie / session，workflow 不需要显式传 token
```

### 模式 B：分页拉全

```yaml
name: 拉完所有 dashboard
steps:
  - name: page_0
    endpoint: Dashboards__get__api_v1_dashboard_
    inputs:
      query:
        page: 0
        page_size: 100
  - name: page_1
    depends_on: [page_0]
    endpoint: Dashboards__get__api_v1_dashboard_
    inputs:
      query:
        page: "$steps.page_0.response.body.next_page"
        page_size: 100
    # 注意：这个模式 v0.1 不内置循环，要手动展开 N 个 step
    # v0.2 计划加 `for_each` 表达式
```

### 模式 C：拉 + 转 + 写

```yaml
name: ETL：从 A 拉数据转存到 B
steps:
  - name: pull_from_a
    endpoint: A__get__api_data
  - name: write_to_b
    depends_on: [pull_from_a]
    endpoint: B__post__api_data
    inputs:
      body:
        # body 是扁平 map，不能整包铺开上游 body。
        # 字段名对齐时逐个映射；对不齐就改用 command 步骤自己拼 JSON。
        payload: "$steps.pull_from_a.response.body"
```

如果上游 body 是对象且字段名与下游一致，逐个映射：

```yaml
      body:
        name: "$steps.pull_from_a.response.body.name"
        age: "$steps.pull_from_a.response.body.age"
```

真要"原样转发整个 body"，只能用进程步骤：

```yaml
  - name: write_to_b
    command: ["curl", "-sS", "-X", "POST", "$input.b_url", "-H", "Content-Type: application/json", "-d", "$steps.pull_from_a.response.body"]
```

（`command` 元素的引用会替换成文本；对象会被序列化成 JSON 字符串。）

### 模式 D：扇出汇总

```yaml
name: 拉 3 个 dashboard 详情汇总
steps:
  - name: detail_a
    endpoint: Dashboards__get__api_v1_dashboard_pk
    inputs: { path_params: { pk: "1" } }
  - name: detail_b
    endpoint: Dashboards__get__api_v1_dashboard_pk
    inputs: { path_params: { pk: "2" } }
  - name: detail_c
    endpoint: Dashboards__get__api_v1_dashboard_pk
    inputs: { path_params: { pk: "3" } }
  - name: aggregate
    depends_on: [detail_a, detail_b, detail_c]
    endpoint: Aggregator__post__api_v1_aggregate
    inputs:
      body:
        # ⚠️ 不能写 items: [a, b, c] —— body 是扁平 string→string map，数组会解析失败
        item_a: "$steps.detail_a.response.body"
        item_b: "$steps.detail_b.response.body"
        item_c: "$steps.detail_c.response.body"
```

**数组型 body 是目前最硬的限制**。三种绕法：

1. **改成扁平字段**（上面这样）——下游能接受 `item_a/item_b/item_c` 就完事；
2. **用进程步骤自己拼**：`command: ["python", "-c", "…"]`，把三段 JSON 塞进 `$steps...` 引用；
3. **先落盘再转发**：进程步骤写文件 → 另一个进程步骤 `curl -d @file`。

如果要扇出的不是 3 个而是 N 个，workflow **没有 `for_each`**——必须手工展开成固定个数的步骤，或者改用 `command` 步骤跑一个循环脚本。

## 本地进程步骤（`command`）

一个 workflow 的步骤除了调接口，也可以跑本机进程。两类步骤混在同一个 DAG 里，对外仍然只是一个 tool —— 这是把多步骤聚合成**原子能力**的方式。

`endpoint` 与 `command` **二选一**：

```yaml
name: 采集并归档
steps:
  - name: fetch
    endpoint: pet__get__pets
  - name: archive
    command: ["cp", "$input.target", "$steps.fetch.response.body.root"]
    cwd: /tmp
    timeout_secs: 30
```

字段：

| 字段 | 说明 |
|---|---|
| `command` | 命令 + 参数**数组**，不经过 shell；元素可用 `$input.x` / `$steps.<n>.…` |
| `cwd` | 工作目录 |
| `env` | 追加环境变量（map） |
| `timeout_secs` | 超时秒数，超时杀进程 |
| `allow_failure` | `true` = 失败不终止 |

输出引用：`$steps.<n>.exec.{exit_code,stdout,stderr}`；stdout 是合法 JSON 时还可用 `.exec.json.<path>`。

注意：

- 进程步骤**不能**写 `inputs`（HTTP 专用），校验会拒绝。
- 命令用数组传，**不要**拼成一整个字符串去 `sh -c`——拼接容易被注入。
- 需要 ssh / 远程执行时，就写成 `["ssh", "host", "..."]` 这样的数组；x-cli 不区分"本地/远程"，它只负责按数组执行。
- **默认拒绝**：`x emit` 与 `x serve` 都必须显式加 `--allow-exec`，否则报错。这是有意为之：进程步骤能在运行 skill 的机器上执行任意命令。

## 嵌套调用另一个 workflow

已经写好并验证过的小流程，可以被更大的流程直接调用：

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
```

- `with` 填子 workflow 的输入；值支持 `$input.x` / `$steps.<n>.…`
- 子流程的输出在 `$steps.<n>.workflow.outputs.<field>`
- 结果里的 `nested` 字段带子流程的全部步骤明细，失败时也能看到断在哪
- 引用不存在 / 成环 / 超过 8 层，emit 阶段就会拒绝
- 嵌套步骤失败**不会**自动重试（子流程内部可能已有 retry）

## 条件执行与重试

复杂流程里经常需要"先检查再决定"和"失败重试"，这两件事都在 step 上声明。

### `when`：条件执行

```yaml
steps:
  - name: check
    command: ["which", "vllm"]
    allow_failure: true                 # 失败不终止，交给下一步判断
  - name: install
    when: "$steps.check.exec.exit_code != 0"
    command: ["pip", "install", "vllm"]
```

文法**只有** `<引用> <比较符> <字面量>`：

- 比较符：`==` `!=` `>` `<` `>=` `<=`
- 引用：`$steps.<step>.<path>` 或 `$input.<name>`
- 字面量：数字 / `true` / `false` / 带引号字符串 / 裸词（当字符串）

**没有** `&&`、`||`、括号、函数调用。需要组合条件时，拆成两个步骤，用 `allow_failure` + 退出码表达。

顺序比较（`>` 等）只对数字成立。后端常把数字放在字符串里，这里允许 `"5" > 3` 这种隐式转换；但 `"abc" > "abd"` 会直接报错，不会给你一个字符串比较结果。

`when` 为假的步骤**跳过**，并且**依赖它的步骤也跳过**——否则下游会拿着不存在的引用去执行。跳过的步骤仍出现在结果里（`skipped: true`），被它供给的 `outputs` 字段会被省略。

### `retry`：失败重试

```yaml
steps:
  - name: call
    endpoint: pet__get__pets
    retry:
      attempts: 3          # 总尝试次数，含首次，1..=10
      backoff_ms: 500      # 线性退避：第 n 次失败等 n*500ms，单次上限 60s
```

只重试**值得重试**的失败：

| 失败 | 重试 |
|---|---|
| HTTP 5xx / 连接错误 / 超时 | ✅ |
| 进程非零退出码 | ✅ |
| HTTP 4xx | ❌ |
| endpoint 不存在 / 输入解析失败 | ❌ |

与 `allow_failure` 的关系：先重试到耗尽，再按 `allow_failure` 决定是否继续往下走。

### 输入输出：别让 agent 猜

```yaml
inputs:
  - name: mode
    type: string
    enum: ["fast", "slow"]
    required: true
outputs:
  the_id: "$steps.create.response.body.id"
  installed: "$steps.check.exec.exit_code"
```

- `enum` / `required` / `schema` 都会进 MCP 的 `inputSchema`，agent 才知道该填什么；
- 不写 `outputs` 时返回"最后一步 body"（历史行为，容易让 agent 猜错）；
- 写了 `outputs` 就返回你声明的字段——**推荐总是写**，尤其多步流程。

## 失败行为

- 某步失败（HTTP 4xx/5xx 或进程非零退出）→ **整个 workflow 立即失败**，后续 step 不跑
- 错误码 `-32011`，`data` 含 `step`，HTTP 步骤另有 `status` / `body`
- **`data.steps` 里带回已完成的步骤**，agent 可以据此判断走到哪一步
- 想让某步失败后继续：给它加 `allow_failure: true`；该步仍会出现在 `steps` 里，带 `failed: true` 与真实 `exit_code` / `stderr`
- **没有 retry**（v0.1）。要等 v0.2 计划加

## 排错速查

| 现象 | 原因 |
|---|---|
| `workflow 不存在` (-32010) | `workflow.run` 的 `workflow` 字段名跟 workflow.yaml 的 `name` 拼写不一致 |
| `step X 引用了不存在的 endpoint` (emit 阶段 bail) | workflow.yaml 里 `endpoint: xxx` 拼错；emitter 会列出所有可用 id |
| `缺外部输入` (-32012) | workflow 有 `inputs` 定义但 `workflow.run` 调用没传 |
| `$input.xxx` 在 emit 阶段 bail | workflow 里引了未定义的 input |
| 环依赖（emit 阶段 bail）| A 依赖 B，B 依赖 A |

完整排错见 `troubleshooting.md`。
