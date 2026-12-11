//! Workflow YAML 解析
//!
//! 把 `workflow.yaml` 反序列化为 IR `Workflow`，并做基本校验：
//! - 步骤名唯一
//! - `$steps.<name>` 引用必须指向前面已定义的 step
//! - endpoint id 必须存在于 ApiSpec.endpoints（这是调用时校验，parse 时不强制）

use crate::error::{Error, Result};
use crate::ir::Workflow;
use std::path::Path;

/// 从文件读 + 解析
pub fn parse_workflow<P: AsRef<Path>>(path: P) -> Result<Workflow> {
    let content = std::fs::read_to_string(path.as_ref())?;
    parse_workflow_str(&content)
}

/// 从字符串解析
pub fn parse_workflow_str(yaml: &str) -> Result<Workflow> {
    let workflow: Workflow = serde_yaml::from_str(yaml)
        .map_err(|e| Error::OpenApiParse(format!("workflow parse: {e}")))?;
    validate(&workflow)?;
    Ok(workflow)
}

fn validate(w: &Workflow) -> Result<()> {
    use std::collections::HashSet;
    let mut seen: HashSet<&str> = HashSet::new();
    for step in &w.steps {
        if !seen.insert(step.name.as_str()) {
            return Err(Error::InvalidIr(format!(
                "workflow step name not unique: {}",
                step.name
            )));
        }
    }
    // 校验步骤动作：endpoint（HTTP）/ command（进程）/ workflow（嵌套）三选一
    for step in &w.steps {
        let actions = [
            step.endpoint.is_some(),
            step.command.is_some(),
            step.workflow.is_some(),
        ]
        .into_iter()
        .filter(|present| *present)
        .count();
        if actions != 1 {
            return Err(Error::InvalidIr(format!(
                "step `{}` 必须且只能设置 endpoint（HTTP）/ command（本地进程）/ workflow（嵌套调用）之一",
                step.name
            )));
        }
        if !step.with.is_empty() && step.workflow.is_none() {
            return Err(Error::InvalidIr(format!(
                "step `{}` 的 with 只能用于嵌套 workflow 步骤",
                step.name
            )));
        }
        if step.workflow.is_some() && step.inputs.has_any() {
            return Err(Error::InvalidIr(format!(
                "step `{}` 是嵌套调用，输入请写在 with 里（inputs 只给 HTTP 步骤用）",
                step.name
            )));
        }

        if let Some(cmd) = &step.command {
            if cmd.is_empty() || cmd[0].trim().is_empty() {
                return Err(Error::InvalidIr(format!(
                    "step `{}` 的 command 不能为空",
                    step.name
                )));
            }
            if step.inputs.has_any() {
                return Err(Error::InvalidIr(format!(
                    "step `{}` 是进程步骤，不支持 inputs；请在 command 数组里直接用 $input.x / $steps.<name>.… 引用",
                    step.name
                )));
            }
            if matches!(step.timeout_secs, Some(0)) {
                return Err(Error::InvalidIr(format!(
                    "step `{}` 的 timeout_secs 必须大于 0",
                    step.name
                )));
            }
        }

        // when：文法必须合法，且引用必须指向已定义的步骤
        if let Some(raw) = &step.when {
            let cond = crate::condition::parse_condition(raw)
                .map_err(|e| Error::InvalidIr(format!("step `{}` 的 when 无效：{e}", step.name)))?;
            for (side, value) in [("左侧", &cond.left), ("右侧", &cond.right)] {
                if let crate::ir::InputRef::StepOutput {
                    step: referenced, ..
                } = crate::ir::InputRef::parse(value)
                {
                    if !seen.contains(referenced.as_str()) {
                        return Err(Error::InvalidIr(format!(
                            "step `{}` 的 when {side}引用了未定义的步骤 `{referenced}`",
                            step.name
                        )));
                    }
                }
            }
        }

        // retry：范围必须有界，避免写出"重试一万次"把后端打挂
        if let Some(retry) = &step.retry {
            if !(1..=10).contains(&retry.attempts) {
                return Err(Error::InvalidIr(format!(
                    "step `{}` 的 retry.attempts 必须在 1..=10，实际 {}",
                    step.name, retry.attempts
                )));
            }
            if retry.backoff_ms > 60_000 {
                return Err(Error::InvalidIr(format!(
                    "step `{}` 的 retry.backoff_ms 不能超过 60000，实际 {}",
                    step.name, retry.backoff_ms
                )));
            }
        }
    }

    // 校验 $steps.<name> 引用
    for step in &w.steps {
        check_refs(&step.inputs.path_params, &seen, &step.name)?;
        check_refs(&step.inputs.query, &seen, &step.name)?;
        check_refs(&step.inputs.headers, &seen, &step.name)?;
        check_refs(&step.inputs.body, &seen, &step.name)?;
        // 进程步骤的引用写在 command 数组里，同样要校验，否则只能等运行时才暴露拼写错误
        if let Some(cmd) = &step.command {
            for (idx, raw) in cmd.iter().enumerate() {
                check_ref_value(raw, &seen, &step.name, &format!("command[{idx}]"))?;
            }
        }
    }
    // 校验 outputs 投影里的引用必须指向已定义的步骤
    for (key, raw) in &w.outputs {
        if let crate::ir::InputRef::StepOutput { step, .. } = crate::ir::InputRef::parse(raw) {
            if !seen.contains(step.as_str()) {
                return Err(Error::InvalidIr(format!(
                    "workflow outputs `{key}` 引用了未定义的步骤 `{step}`"
                )));
            }
        }
    }

    // 校验 depends_on 引用
    for step in &w.steps {
        for dep in &step.depends_on {
            if !seen.contains(dep.as_str()) {
                return Err(Error::InvalidIr(format!(
                    "step `{}` depends on unknown step `{}`",
                    step.name, dep
                )));
            }
            if dep == &step.name {
                return Err(Error::InvalidIr(format!(
                    "step `{}` depends on itself",
                    step.name
                )));
            }
        }
    }
    // 环检测
    detect_cycles(w)?;
    Ok(())
}

fn check_refs(
    map: &std::collections::BTreeMap<String, String>,
    seen: &std::collections::HashSet<&str>,
    step_name: &str,
) -> Result<()> {
    for (k, v) in map {
        check_ref_value(v, seen, step_name, k)?;
    }
    Ok(())
}

/// 校验单个字符串里的 `$steps.<name>` 引用指向已定义的步骤
fn check_ref_value(
    raw: &str,
    seen: &std::collections::HashSet<&str>,
    step_name: &str,
    field: &str,
) -> Result<()> {
    use crate::ir::InputRef;
    if let InputRef::StepOutput { step, .. } = InputRef::parse(raw) {
        if !seen.contains(step.as_str()) {
            return Err(Error::InvalidIr(format!(
                "step `{}` references unknown step `{}` (field {})",
                step_name, step, field
            )));
        }
    }
    Ok(())
}

/// 允许的最大嵌套深度
pub const MAX_NESTING: usize = 8;

/// 校验一组 workflow 之间的嵌套关系
///
/// - 每个 `workflow:` 步骤引用的名字必须存在
/// - 嵌套不得成环（A→B→A）
/// - 嵌套深度不超过 [`MAX_NESTING`]
///
/// 单条 workflow 的自身校验仍由 [`parse_workflow_str`] / [`validate_with_spec`] 负责；
/// 这个函数只处理"跨 workflow"的约束，因此必须在拿到全部 workflow 之后调用。
pub fn validate_workflows(workflows: &[Workflow]) -> Result<()> {
    use std::collections::BTreeMap;

    let index: BTreeMap<&str, &Workflow> = workflows.iter().map(|w| (w.name.as_str(), w)).collect();

    // 1) 引用的 workflow 必须存在
    for wf in workflows {
        for step in &wf.steps {
            let Some(target) = &step.workflow else {
                continue;
            };
            if !index.contains_key(target.as_str()) {
                return Err(Error::InvalidIr(format!(
                    "workflow `{}` 的 step `{}` 引用了不存在的 workflow `{target}`",
                    wf.name, step.name
                )));
            }
        }
    }

    // 2) 环 + 深度
    let mut done: std::collections::HashSet<&str> = std::collections::HashSet::new();
    for wf in workflows {
        let mut stack: Vec<&str> = Vec::new();
        visit_nesting(wf.name.as_str(), &index, &mut stack, &mut done)?;
    }
    Ok(())
}

fn visit_nesting<'a>(
    name: &'a str,
    index: &std::collections::BTreeMap<&'a str, &'a Workflow>,
    stack: &mut Vec<&'a str>,
    done: &mut std::collections::HashSet<&'a str>,
) -> Result<()> {
    if done.contains(name) {
        return Ok(());
    }
    if stack.contains(&name) {
        let mut cycle: Vec<&str> = stack.clone();
        cycle.push(name);
        return Err(Error::InvalidIr(format!(
            "workflow 嵌套成环：{}",
            cycle.join(" → ")
        )));
    }
    if stack.len() >= MAX_NESTING {
        return Err(Error::InvalidIr(format!(
            "workflow 嵌套深度超过 {MAX_NESTING} 层：{} → {name}",
            stack.join(" → ")
        )));
    }

    stack.push(name);
    if let Some(wf) = index.get(name) {
        for step in &wf.steps {
            if let Some(target) = &step.workflow {
                visit_nesting(target, index, stack, done)?;
            }
        }
    }
    stack.pop();
    done.insert(name);
    Ok(())
}

/// 验证 workflow 与 ApiSpec 的对齐
///
/// 检查：
/// - 所有 `endpoint` id 必须在 ApiSpec.endpoints 中存在
/// - 所有 `$input.xxx` 引用必须在 workflow.inputs 中定义
/// - 标准 validate() 校验（步骤名唯一、依赖链无环等）
pub fn validate_with_spec(w: &Workflow, spec: &crate::ir::ApiSpec) -> Result<()> {
    // 先做标准校验
    validate(w)?;

    // 校验 endpoint id 存在（进程步骤跳过）
    for step in &w.steps {
        let Some(endpoint) = &step.endpoint else {
            continue;
        };
        if !spec.endpoints.contains_key(endpoint) {
            return Err(Error::InvalidIr(format!(
                "step `{}` 引用了不存在的 endpoint `{}`\n可用 endpoint: {:?}",
                step.name,
                endpoint,
                spec.endpoints.keys().collect::<Vec<_>>()
            )));
        }
    }

    // 校验 $input.xxx 引用
    let input_names: std::collections::HashSet<_> =
        w.inputs.iter().map(|i| i.name.as_str()).collect();
    for step in &w.steps {
        check_input_refs(&step.inputs.path_params, &input_names, &step.name)?;
        check_input_refs(&step.inputs.query, &input_names, &step.name)?;
        check_input_refs(&step.inputs.headers, &input_names, &step.name)?;
        check_input_refs(&step.inputs.body, &input_names, &step.name)?;
    }

    Ok(())
}

fn check_input_refs(
    map: &std::collections::BTreeMap<String, String>,
    input_names: &std::collections::HashSet<&str>,
    step_name: &str,
) -> Result<()> {
    use crate::ir::InputRef;
    for (k, v) in map {
        if let InputRef::Input(name) = InputRef::parse(v) {
            if !input_names.contains(name.as_str()) {
                return Err(Error::InvalidIr(format!(
                    "step `{}` 引用了未定义的 input `{}` (field {})\n已定义的 inputs: {:?}",
                    step_name, name, k, input_names
                )));
            }
        }
    }
    Ok(())
}

/// 检测 workflow DAG 中的环
fn detect_cycles(w: &Workflow) -> Result<()> {
    use std::collections::HashMap;
    // 任何 step 有 depends_on 才走拓扑校验
    let has_depends = w.steps.iter().any(|s| !s.depends_on.is_empty());
    if !has_depends {
        return Ok(());
    }

    // 邻接表：step -> 它依赖的 step
    let mut deps: HashMap<&str, Vec<&str>> = HashMap::new();
    for step in &w.steps {
        deps.insert(
            step.name.as_str(),
            step.depends_on.iter().map(|s| s.as_str()).collect(),
        );
    }

    // 拓扑排序（Kahn's algorithm）检测环
    let mut in_degree: HashMap<&str, usize> = HashMap::new();
    for (name, dep_list) in &deps {
        in_degree.insert(name, dep_list.len());
    }

    let mut queue: Vec<&str> = in_degree
        .iter()
        .filter(|(_, d)| **d == 0)
        .map(|(n, _)| *n)
        .collect();
    // 稳定排序：按 step 在数组中的原始位置
    let order: Vec<&str> = w.steps.iter().map(|s| s.name.as_str()).collect();
    queue.sort_by_key(|n| order.iter().position(|x| x == n).unwrap_or(usize::MAX));

    let mut visited = 0;
    while let Some(name) = queue.pop() {
        visited += 1;
        // 找依赖了这个 step 的 step（反向遍历）
        for (n, dep_list) in &deps {
            if dep_list.contains(&name) {
                // in_degree 的 key 与 deps 完全同源（上面用同一份 deps 构造），
                // 取不到只可能是内部状态损坏；用 if let 避免 panic。
                if let Some(d) = in_degree.get_mut(n) {
                    *d -= 1;
                    if *d == 0 {
                        queue.push(n);
                    }
                }
            }
        }
        queue.sort_by_key(|n| order.iter().position(|x| x == n).unwrap_or(usize::MAX));
    }

    if visited < deps.len() {
        return Err(Error::InvalidIr(
            "workflow has a cycle in depends_on".to_string(),
        ));
    }
    Ok(())
}
