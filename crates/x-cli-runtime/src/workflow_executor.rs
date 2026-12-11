//! Workflow 运行时执行器
//!
//! 按数组顺序执行 workflow 的每个 step，构造 call_params（用 InputRef 解析
//! 把 `$input.xxx` 和 `$steps.<name>.<path>` 替换成实际值），用 HttpCaller 调
//! 后端，把响应存到 step_outputs 供后续 step 引用。

use crate::http::HttpCaller;
use serde_json::{Map, Value};
use std::collections::{BTreeMap, HashMap};
use std::sync::Arc;
use tokio::process::Command;
use tracing::warn;
use x_cli_core::ir::{ApiSpec, InputRef, StepInputs, Workflow, WorkflowStep};
use x_cli_core::protocol::{error_code, RpcError, WorkflowRunResult, WorkflowStepResult};

/// Workflow 运行时执行器，负责按序执行 workflow 的每个步骤。
pub struct WorkflowExecutor {
    spec: Arc<ApiSpec>,
    workflows: BTreeMap<String, Arc<Workflow>>,
    base_url: Option<String>,
    http_caller: HttpCaller,
}

impl WorkflowExecutor {
    /// 创建一个新的 WorkflowExecutor。
    pub fn new(
        spec: Arc<ApiSpec>,
        workflows: BTreeMap<String, Arc<Workflow>>,
        base_url: Option<String>,
        http_caller: HttpCaller,
    ) -> Self {
        Self {
            spec,
            workflows,
            base_url,
            http_caller,
        }
    }

    /// 获取底层 HTTP 调用器。
    pub fn http_caller(&self) -> &HttpCaller {
        &self.http_caller
    }

    /// 获取 base URL（用于覆盖 OpenAPI spec 中的 server URL）。
    pub fn base_url(&self) -> &Option<String> {
        &self.base_url
    }

    /// 执行一个 workflow
    pub async fn run(&self, name: &str, inputs: Value) -> Result<WorkflowRunResult, RpcError> {
        let workflow = self
            .workflows
            .get(name)
            .ok_or_else(|| RpcError {
                code: error_code::WORKFLOW_NOT_FOUND,
                message: format!("workflow not found: {name}"),
                data: None,
            })?
            .clone();

        // 校验外部 inputs
        let input_obj = inputs.as_object().cloned().unwrap_or_default();

        // 决定执行顺序：默认数组顺序；任何 step 有 depends_on 走拓扑序
        let order = execution_order(&workflow)?;

        let mut step_outputs: HashMap<String, Value> = HashMap::new();
        let mut results: Vec<WorkflowStepResult> = Vec::new();

        for step in order {
            // 按动作类型分派：HTTP 调接口，exec 跑本地进程
            let outcome = match (&step.endpoint, &step.command) {
                (Some(endpoint), None) => {
                    self.run_http_step(step, endpoint, &input_obj, &step_outputs)
                        .await
                }
                (None, Some(command)) => {
                    run_exec_step(step, command, &input_obj, &step_outputs).await
                }
                // 二选一已由 x_cli_core::workflow::validate 保证，这里兜底返回而不是 panic
                _ => StepOutcome::failed(
                    step,
                    "step 必须且只能设置 endpoint 或 command 之一".to_string(),
                ),
            };

            // 无论成败都先保留结果与输出信封：agent 需要看到已经完成的步骤
            results.push(outcome.result);
            if let Some(envelope) = outcome.envelope {
                step_outputs.insert(step.name.clone(), envelope);
            }

            if let Some(err) = outcome.error {
                if step.allow_failure {
                    // 声明了 allow_failure：记录失败但继续，下游可用
                    // $steps.<name>.exec.exit_code 自行判断
                    warn!(step = %step.name, error = %err, "workflow step failed (allow_failure=true)");
                    continue;
                }
                // 错误数据保持向后兼容：HTTP 失败仍带 status / body，
                // 再追加 steps（已完成步骤明细），方便 agent 判断进度
                let mut data = serde_json::Map::new();
                data.insert("step".to_string(), Value::String(step.name.clone()));
                if let Some(last) = results.last() {
                    if last.kind == "http" {
                        data.insert("status".to_string(), Value::from(last.status));
                        data.insert("body".to_string(), last.body.clone());
                    }
                }
                data.insert("steps".to_string(), serde_json::json!(results));

                return Err(RpcError {
                    code: outcome
                        .error_code
                        .unwrap_or(error_code::WORKFLOW_STEP_FAILED),
                    message: format!("step `{}`: {err}", step.name),
                    data: Some(Value::Object(data)),
                });
            }
        }

        // 有显式 outputs 投影时按投影返回；否则沿用历史行为（最后一步 body/json）
        let outputs = if workflow.outputs.is_empty() {
            results.last().and_then(|r| {
                if r.body.is_null() {
                    None
                } else {
                    Some(r.body.clone())
                }
            })
        } else {
            let mut projected = serde_json::Map::new();
            for (key, raw) in &workflow.outputs {
                let value =
                    resolve_value(raw, &input_obj, &step_outputs).map_err(|e| RpcError {
                        code: error_code::WORKFLOW_INPUT_INVALID,
                        message: format!("output `{key}`: {e}"),
                        data: None,
                    })?;
                projected.insert(key.clone(), value);
            }
            Some(Value::Object(projected))
        };

        Ok(WorkflowRunResult {
            status: "ok".to_string(),
            steps: results,
            outputs,
        })
    }

    /// 执行一个 HTTP 步骤
    async fn run_http_step(
        &self,
        step: &WorkflowStep,
        endpoint_id: &str,
        input_obj: &Map<String, Value>,
        step_outputs: &HashMap<String, Value>,
    ) -> StepOutcome {
        // 解析 step 的 inputs
        let call_params = match self.build_call_params(&step.inputs, input_obj, step_outputs) {
            Ok(p) => p,
            Err(e) => {
                return StepOutcome::failed_with_code(step, e, error_code::WORKFLOW_INPUT_INVALID)
            }
        };

        // 找 endpoint
        let Some(endpoint) = self.spec.endpoints.get(endpoint_id) else {
            return StepOutcome::failed_with_code(
                step,
                format!("references unknown endpoint `{endpoint_id}`"),
                error_code::ENDPOINT_NOT_FOUND,
            );
        };

        let resp = match self
            .http_caller
            .call(
                endpoint,
                self.base_url.as_deref(),
                &Value::Object(call_params.path_params),
                &Value::Object(call_params.query),
                &Value::Object(call_params.headers),
                call_params.body.as_ref(),
            )
            .await
        {
            Ok(r) => r,
            Err(e) => {
                warn!(step = %step.name, error = %e, "workflow step HTTP failed");
                return StepOutcome::failed(step, format!("HTTP failed: {e}"));
            }
        };

        let status = resp.status;
        let body = resp.body;
        let envelope = serde_json::json!({
            "response": {
                "status": status,
                "body": body,
            }
        });

        let failed = status >= 400;
        let result = WorkflowStepResult {
            name: step.name.clone(),
            kind: "http".to_string(),
            endpoint: Some(endpoint_id.to_string()),
            status,
            body: body.clone(),
            exit_code: None,
            stdout: None,
            stderr: None,
            failed,
        };

        StepOutcome {
            result,
            envelope: Some(envelope),
            error: if failed {
                Some(format!("返回 {status} (endpoint: {endpoint_id})"))
            } else {
                None
            },
            error_code: None,
        }
    }

    /// 把 step.inputs 里所有 `$input.xxx` / `$steps.<name>.<path>` 替换成实际值
    fn build_call_params(
        &self,
        inputs: &StepInputs,
        input_obj: &Map<String, Value>,
        step_outputs: &HashMap<String, Value>,
    ) -> Result<CallParamsBuilt, String> {
        let path_params = resolve_map(&inputs.path_params, input_obj, step_outputs)?;
        let query = resolve_map(&inputs.query, input_obj, step_outputs)?;
        let headers = resolve_map(&inputs.headers, input_obj, step_outputs)?;
        // body 是 object map，组装成 object
        let body = if inputs.body.is_empty() {
            None
        } else {
            let mut obj = Map::new();
            for (k, v) in &inputs.body {
                let resolved = resolve_value(v, input_obj, step_outputs)?;
                obj.insert(k.clone(), resolved);
            }
            Some(Value::Object(obj))
        };
        Ok(CallParamsBuilt {
            path_params,
            query,
            headers,
            body,
        })
    }
}

/// 单步执行结果：结果条目 + 供下游引用的输出信封 + 失败信息
struct StepOutcome {
    /// 写进 `WorkflowRunResult.steps` 的条目（失败时同样保留）
    result: WorkflowStepResult,
    /// 供 `$steps.<name>.…` 引用的输出信封
    envelope: Option<Value>,
    /// 失败描述（`None` = 成功）
    error: Option<String>,
    /// 失败时使用的 JSON-RPC 错误码（`None` = WORKFLOW_STEP_FAILED）
    error_code: Option<i32>,
}

impl StepOutcome {
    /// 构造一个失败结果（默认错误码 `WORKFLOW_STEP_FAILED`）
    fn failed(step: &WorkflowStep, message: String) -> Self {
        Self::failed_with_code(step, message, error_code::WORKFLOW_STEP_FAILED)
    }

    /// 构造一个带指定错误码的失败结果
    fn failed_with_code(step: &WorkflowStep, message: String, code: i32) -> Self {
        Self {
            result: WorkflowStepResult {
                name: step.name.clone(),
                kind: step.kind().to_string(),
                endpoint: step.endpoint.clone(),
                status: 0,
                body: Value::Null,
                exit_code: None,
                stdout: None,
                stderr: None,
                failed: true,
            },
            envelope: None,
            error: Some(message),
            error_code: Some(code),
        }
    }
}

/// 执行一个进程步骤。
///
/// - 命令以**数组**形式传给 execve，不经过 shell，避免拼接注入
/// - 参数里的 `$input.x` / `$steps.<name>.…` 先解析成实际值
/// - 超时会把子进程杀掉（`kill_on_drop`）
async fn run_exec_step(
    step: &WorkflowStep,
    command: &[String],
    input_obj: &Map<String, Value>,
    step_outputs: &HashMap<String, Value>,
) -> StepOutcome {
    // 解析参数里的引用
    let mut argv: Vec<String> = Vec::with_capacity(command.len());
    for (idx, raw) in command.iter().enumerate() {
        match resolve_value(raw, input_obj, step_outputs) {
            Ok(v) => argv.push(value_to_arg(&v)),
            Err(e) => {
                return StepOutcome::failed_with_code(
                    step,
                    format!("command[{idx}]: {e}"),
                    error_code::WORKFLOW_INPUT_INVALID,
                )
            }
        }
    }

    let mut cmd = Command::new(&argv[0]);
    cmd.args(&argv[1..]);
    // 超时后 future 被丢弃时把子进程一并杀掉，避免留下孤儿进程
    cmd.kill_on_drop(true);
    if let Some(cwd) = &step.cwd {
        cmd.current_dir(cwd);
    }
    for (k, v) in &step.env {
        cmd.env(k, v);
    }

    let output = match step.timeout_secs {
        Some(secs) => {
            let dur = std::time::Duration::from_secs(secs);
            match tokio::time::timeout(dur, cmd.output()).await {
                Ok(r) => r,
                Err(_) => {
                    return StepOutcome::failed(step, format!("执行超时（>{secs}s），已终止"));
                }
            }
        }
        None => cmd.output().await,
    };

    let output = match output {
        Ok(o) => o,
        Err(e) => return StepOutcome::failed(step, format!("无法执行 `{}`: {e}", argv[0])),
    };

    let exit_code = output.status.code().unwrap_or(-1);
    let stdout = String::from_utf8_lossy(&output.stdout).to_string();
    let stderr = String::from_utf8_lossy(&output.stderr).to_string();
    let ok = output.status.success();

    // stdout 是合法 JSON 就解析出来，供 `$steps.<name>.exec.json.<path>` 引用
    let body = serde_json::from_str::<Value>(stdout.trim()).unwrap_or(Value::Null);

    let envelope = serde_json::json!({
        "exec": {
            "exit_code": exit_code,
            "stdout": stdout,
            "stderr": stderr,
            "json": body,
        }
    });

    let result = WorkflowStepResult {
        name: step.name.clone(),
        kind: "exec".to_string(),
        endpoint: None,
        status: 0,
        body: body.clone(),
        exit_code: Some(exit_code),
        stdout: Some(stdout),
        stderr: Some(stderr),
        failed: !ok,
    };

    StepOutcome {
        result,
        envelope: Some(envelope),
        error: if ok {
            None
        } else {
            Some(format!("退出码 {exit_code}"))
        },
        error_code: None,
    }
}

/// 把解析后的值转成命令行参数
fn value_to_arg(v: &Value) -> String {
    match v {
        Value::String(s) => s.clone(),
        other => other.to_string(),
    }
}

struct CallParamsBuilt {
    path_params: Map<String, Value>,
    query: Map<String, Value>,
    headers: Map<String, Value>,
    body: Option<Value>,
}

fn resolve_map(
    src: &BTreeMap<String, String>,
    input_obj: &Map<String, Value>,
    step_outputs: &HashMap<String, Value>,
) -> Result<Map<String, Value>, String> {
    let mut out = Map::new();
    for (k, v) in src {
        let resolved = resolve_value(v, input_obj, step_outputs)?;
        out.insert(k.clone(), resolved);
    }
    Ok(out)
}

fn resolve_value(
    raw: &str,
    input_obj: &Map<String, Value>,
    step_outputs: &HashMap<String, Value>,
) -> Result<Value, String> {
    match InputRef::parse(raw) {
        InputRef::Input(name) => input_obj
            .get(&name)
            .cloned()
            .ok_or_else(|| format!("missing workflow input `{name}`")),
        InputRef::StepOutput { step, path } => {
            let step_value = step_outputs
                .get(&step)
                .ok_or_else(|| format!("step output `{step}` not available"))?;
            lookup_path(step_value, &path)
                .ok_or_else(|| format!("path `{}` not found in step `{step}`", path.join(".")))
        }
        InputRef::Static(s) => Ok(Value::String(s)),
    }
}

fn lookup_path(root: &Value, path: &[String]) -> Option<Value> {
    let mut cur = root;
    for p in path {
        cur = cur.get(p.as_str())?;
    }
    Some(cur.clone())
}

/// 决定 step 执行顺序：
/// - 如果所有 step.depends_on 都是空，按数组顺序
/// - 否则按 Kahn's 拓扑排序（稳定：同层按数组位置）
fn execution_order(workflow: &Workflow) -> Result<Vec<&WorkflowStep>, RpcError> {
    let has_deps = workflow.steps.iter().any(|s| !s.depends_on.is_empty());
    if !has_deps {
        return Ok(workflow.steps.iter().collect());
    }

    use std::collections::{BTreeMap, HashMap};
    // 计算每个 step 的 in-degree
    let mut in_degree: HashMap<&str, usize> = HashMap::new();
    let name_to_idx: BTreeMap<&str, usize> = workflow
        .steps
        .iter()
        .enumerate()
        .map(|(i, s)| (s.name.as_str(), i))
        .collect();
    for step in &workflow.steps {
        in_degree.insert(step.name.as_str(), step.depends_on.len());
    }

    // 拓扑序
    let mut ready: Vec<&str> = in_degree
        .iter()
        .filter(|(_, d)| **d == 0)
        .map(|(n, _)| *n)
        .collect();
    // 稳定：按数组位置
    ready.sort_by_key(|n| name_to_idx.get(n).copied().unwrap_or(usize::MAX));

    let mut order: Vec<&WorkflowStep> = Vec::with_capacity(workflow.steps.len());
    while let Some(name) = ready.pop() {
        // ready 里的名字都来自 workflow.steps，索引必然存在。
        // 取不到时返回内部错误码而不是 panic —— 库代码 panic 会绕过 JSON-RPC 错误契约。
        let idx = name_to_idx.get(name).copied().ok_or_else(|| RpcError {
            code: error_code::INTERNAL_ERROR,
            message: format!("workflow 拓扑排序内部状态不一致：step `{name}` 不在索引中"),
            data: None,
        })?;
        order.push(&workflow.steps[idx]);

        // 找依赖了 `name` 的 step，in_degree -1
        for s in &workflow.steps {
            if s.depends_on.iter().any(|d| d == name) {
                if let Some(d) = in_degree.get_mut(s.name.as_str()) {
                    *d -= 1;
                    if *d == 0 {
                        ready.push(s.name.as_str());
                    }
                }
            }
        }
        ready.sort_by_key(|n| name_to_idx.get(n).copied().unwrap_or(usize::MAX));
    }

    Ok(order)
}
