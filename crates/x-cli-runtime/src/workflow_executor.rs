//! Workflow 运行时执行器
//!
//! 按数组顺序执行 workflow 的每个 step，构造 call_params（用 InputRef 解析
//! 把 `$input.xxx` 和 `$steps.<name>.<path>` 替换成实际值），用 HttpCaller 调
//! 后端，把响应存到 step_outputs 供后续 step 引用。

use crate::http::HttpCaller;
use serde_json::{Map, Value};
use std::collections::{BTreeMap, HashMap};
use std::sync::Arc;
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
            // 解析 step 的 inputs
            let call_params = match self.build_call_params(&step.inputs, &input_obj, &step_outputs)
            {
                Ok(p) => p,
                Err(e) => {
                    return Err(RpcError {
                        code: error_code::WORKFLOW_INPUT_INVALID,
                        message: format!("step `{}`: {e}", step.name),
                        data: None,
                    });
                }
            };

            // 找 endpoint
            let endpoint = self
                .spec
                .endpoints
                .get(&step.endpoint)
                .ok_or_else(|| RpcError {
                    code: error_code::ENDPOINT_NOT_FOUND,
                    message: format!(
                        "step `{}` references unknown endpoint `{}`",
                        step.name, step.endpoint
                    ),
                    data: None,
                })?;

            // 调 HTTP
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
                    warn!(step = %step.name, error = %e, "workflow step failed");
                    return Err(RpcError {
                        code: error_code::WORKFLOW_STEP_FAILED,
                        message: format!("step `{}` HTTP failed: {e}", step.name),
                        data: Some(serde_json::json!({
                            "step": step.name,
                            "endpoint": step.endpoint,
                        })),
                    });
                }
            };

            // 存输出（用 response 包装，方便路径引用 $steps.<name>.response.body.<path>）
            let body_for_next = resp.body.clone();
            step_outputs.insert(
                step.name.clone(),
                serde_json::json!({
                    "response": {
                        "status": resp.status,
                        "body": resp.body,
                    }
                }),
            );

            results.push(WorkflowStepResult {
                name: step.name.clone(),
                endpoint: step.endpoint.clone(),
                status: resp.status,
                body: resp.body,
            });

            // 4xx/5xx 也算 step 失败（按 HTTP 状态码）
            if resp.status >= 400 {
                return Err(RpcError {
                    code: error_code::WORKFLOW_STEP_FAILED,
                    message: format!(
                        "step `{}` returned {} (endpoint: {})",
                        step.name, resp.status, step.endpoint
                    ),
                    data: Some(serde_json::json!({
                        "step": step.name,
                        "status": resp.status,
                        "body": body_for_next,
                    })),
                });
            }
        }

        // outputs = 最后一步 body
        let outputs = results.last().map(|r| r.body.clone());

        Ok(WorkflowRunResult {
            status: "ok".to_string(),
            steps: results,
            outputs,
        })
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
