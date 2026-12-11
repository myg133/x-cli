//! 生成期聚类
//!
//! OpenAPI spec 描述的是**接口**，不是业务。能从 spec 里可靠推断的东西很少，
//! 其中唯一真正可靠的一种是：**两个接口之间存在数据依赖**——
//! 比如"创建"返回的 id，正好是"查询"的路径参数。
//!
//! 所以这里只做这一种聚类，而且产物一律是**草稿**：写入 `workflows/_candidates/`，
//! 必须人工复核语义、确认 tool 名之后移进 `workflows/` 才会被 `x serve` 加载。
//!
//! 不做的事：
//! - 不自动把草稿合并进最终 skill（tool 名即 ABI，猜错就是破坏）
//! - 不猜业务语义（"加标签"要调 3 个接口这种事，spec 里看不出来）
//! - 不做基于 tags 的粗暴分组（tags 通常过粗，产出的是噪音而不是能力）

use crate::ir::{
    ApiSpec, Endpoint, HttpMethod, ParamLocation, SchemaRef, StepInputs, Workflow, WorkflowInput,
    WorkflowStep,
};
use std::collections::BTreeMap;

/// 一个聚类候选：草稿 workflow + 推断理由
pub struct ClusterCandidate {
    /// 候选 workflow，可直接序列化成 `workflow.yaml`
    pub workflow: Workflow,
    /// 推断理由，供人复核时判断这个组合是否真的成立
    pub rationale: String,
}

/// 从 spec 里推断"创建 → 回读"组合，产出 workflow 草稿。
///
/// 规则（全部可解释、确定性，不做概率猜测）：
/// 1. 生产者：`POST` / `PUT`，2xx 响应体是对象，且含"主键"字段
/// 2. 消费者：`GET`，有 path / query 参数是"主键"
/// 3. 两者的集合根相同（`/pets` 与 `/pets/{petId}` 都归到 `pets`）
/// 4. 主键字段与参数指向同一资源（`id` / `petId` 对 `pets` 成立，`name` 不成立）
///
/// `existing` 里已有的组合会被跳过，避免和手写 workflow 重复。
/// 结果按名字排序，最多返回 `max` 个。
pub fn cluster_create_then_read(
    spec: &ApiSpec,
    existing: &[Workflow],
    max: usize,
) -> Vec<ClusterCandidate> {
    // 手写 workflow 已覆盖的 (步骤A, 步骤B) 组合，避免产出重复草稿
    let mut covered: Vec<(String, String)> = Vec::new();
    for wf in existing {
        let ids: Vec<&str> = wf
            .steps
            .iter()
            .filter_map(|s| s.endpoint.as_deref())
            .collect();
        for a in &ids {
            for b in &ids {
                covered.push((a.to_string(), b.to_string()));
            }
        }
    }

    let endpoints: Vec<&Endpoint> = spec.endpoints.values().collect();
    let mut out: Vec<ClusterCandidate> = Vec::new();

    for producer in &endpoints {
        if !matches!(producer.method, HttpMethod::Post | HttpMethod::Put) {
            continue;
        }
        let Some(root) = collection_root(&producer.path) else {
            continue;
        };
        let Some(id_field) = response_id_field(producer, &root) else {
            continue;
        };

        // 同一个资源下找第一个 GET 主键接口（按 id 排序，保证确定性）
        let mut consumers: Vec<&&Endpoint> = endpoints
            .iter()
            .filter(|e| e.method == HttpMethod::Get)
            .filter(|e| collection_root(&e.path).as_deref() == Some(root.as_str()))
            .filter(|e| e.id != producer.id)
            .collect();
        consumers.sort_by(|a, b| a.id.cmp(&b.id));

        let Some(consumer) = consumers
            .into_iter()
            .find(|e| consumer_id_param(e, &root).is_some())
        else {
            continue;
        };
        let Some((param, is_path)) = consumer_id_param(consumer, &root) else {
            continue;
        };

        if covered
            .iter()
            .any(|(a, b)| a == &producer.id && b == &consumer.id)
        {
            continue;
        }

        out.push(build_candidate(
            &root, producer, &id_field, consumer, &param, is_path,
        ));
    }

    out.sort_by(|a, b| a.workflow.name.cmp(&b.workflow.name));
    out.dedup_by(|a, b| a.workflow.name == b.workflow.name);
    out.truncate(max);
    out
}

/// 路径所属的集合根：取第一个 `{param}` 段之前的段；没有参数段则取最后一段。
///
/// `/pets` → `pets`；`/pets/{petId}` → `pets`；`/api/v1/pets/{id}` → `pets`
fn collection_root(path: &str) -> Option<String> {
    let segs: Vec<&str> = path.split('/').filter(|s| !s.is_empty()).collect();
    if segs.is_empty() {
        return None;
    }
    let first_param = segs.iter().position(|s| s.contains('{'));
    let root = match first_param {
        Some(0) => return None,
        Some(i) => segs[i - 1],
        None => segs[segs.len() - 1],
    };
    Some(root.to_string())
}

/// 名字归一化：只保留字母数字并转小写，让 `id` / `petId` / `pet_id` 可比较
fn normalize(name: &str) -> String {
    name.chars()
        .filter(|c| c.is_ascii_alphanumeric())
        .map(|c| c.to_ascii_lowercase())
        .collect()
}

/// 字段名是否是该资源的"主键"。
///
/// 只认三种确定的写法，不做模糊猜测：
/// - `id`
/// - `pk`（Django REST Framework 的主键惯例，Superset 等后端都用它）
/// - `<资源单数>id`（`petId` 之于 `pets`）
fn is_id_for_resource(name: &str, root: &str) -> bool {
    let n = normalize(name);
    if n == "id" || n == "pk" {
        return true;
    }
    let singular = normalize(root.strip_suffix('s').unwrap_or(root));
    !singular.is_empty() && n == format!("{singular}id")
}

/// 生产者：2xx 响应体对象里第一个能当主键的字段名
fn response_id_field(ep: &Endpoint, root: &str) -> Option<String> {
    let resp = ep
        .responses
        .iter()
        .find(|r| (200..300).contains(&r.status) && r.schema.is_some())?;
    let resolved = resp.schema.as_ref()?.resolved.as_deref()?;
    resolved
        .properties
        .keys()
        .find(|name| is_id_for_resource(name, root))
        .cloned()
}

/// 消费者：GET 接口上第一个能当主键的参数，返回 (参数名, 是否 path 参数)
///
/// path 参数必须是**详情接口**（`/<root>/{param}` 结尾）。否则 `/{pk}/cache_screenshot/`
/// 这类子资源也会命中——它们消费的不是"创建出来的那个实体"。
fn consumer_id_param(ep: &Endpoint, root: &str) -> Option<(String, bool)> {
    let path = ep.path.trim_end_matches('/');
    for p in &ep.params {
        if !is_id_for_resource(&p.name, root) {
            continue;
        }
        match p.location {
            ParamLocation::Path => {
                if path.ends_with(&format!("/{{{}}}", p.name)) {
                    return Some((p.name.clone(), true));
                }
            }
            ParamLocation::Query => return Some((p.name.clone(), false)),
            _ => {}
        }
    }
    None
}

/// 组装候选 workflow
fn build_candidate(
    root: &str,
    producer: &Endpoint,
    id_field: &str,
    consumer: &Endpoint,
    param: &str,
    is_path: bool,
) -> ClusterCandidate {
    let mut inputs: Vec<WorkflowInput> = Vec::new();
    let mut body: BTreeMap<String, String> = BTreeMap::new();

    // 创建步骤的请求体字段 → workflow 的外部输入。
    // 主键字段跳过：POST 的主键通常由服务端生成，让调用方填 id 反而制造语义混乱。
    if let Some(rb) = &producer.request_body {
        if let Some(resolved) = rb.schema.resolved.as_deref() {
            for (name, prop) in &resolved.properties {
                if is_id_for_resource(name, root) {
                    continue;
                }
                inputs.push(WorkflowInput {
                    name: name.clone(),
                    r#type: json_type(prop),
                    description: prop.description.clone(),
                    default: None,
                    required: None,
                    r#enum: None,
                    schema: None,
                });
                body.insert(name.clone(), format!("$input.{name}"));
            }
        }
    }

    let reference = format!("$steps.create.response.body.{id_field}");

    let create = WorkflowStep {
        name: "create".to_string(),
        description: Some(format!("调用 `{}`", producer.id)),
        endpoint: Some(producer.id.clone()),
        command: None,
        cwd: None,
        env: BTreeMap::new(),
        timeout_secs: None,
        allow_failure: false,
        when: None,
        retry: None,
        workflow: None,
        with: BTreeMap::new(),
        depends_on: Vec::new(),
        inputs: StepInputs {
            body,
            ..Default::default()
        },
    };

    let mut read_inputs = StepInputs::default();
    if is_path {
        read_inputs
            .path_params
            .insert(param.to_string(), reference.clone());
    } else {
        read_inputs
            .query
            .insert(param.to_string(), reference.clone());
    }

    let read = WorkflowStep {
        name: "read".to_string(),
        description: Some(format!("用创建返回的 `{id_field}` 调用 `{}`", consumer.id)),
        endpoint: Some(consumer.id.clone()),
        command: None,
        cwd: None,
        env: BTreeMap::new(),
        timeout_secs: None,
        allow_failure: false,
        when: None,
        retry: None,
        workflow: None,
        with: BTreeMap::new(),
        depends_on: vec!["create".to_string()],
        inputs: read_inputs,
    };

    let name = format!("{}_create_and_read", sanitize_name(root));
    let rationale = format!(
        "`{}` 的 2xx 响应含字段 `{id_field}`，`{}` 的参数 `{param}` 指向同一资源 `{root}`",
        producer.id, consumer.id
    );

    ClusterCandidate {
        workflow: Workflow {
            name: name.clone(),
            description: Some(format!(
                "自动生成的候选组合（{rationale}）。\
                 请复核语义后确认 tool 名，并把本文件从 workflows/_candidates/ 移到 workflows/ 才会生效。"
            )),
            inputs,
            // 显式投影：agent 只需看这两个字段，不用自己去 resut 里翻步骤
            outputs: {
                let mut m = BTreeMap::new();
                m.insert("id".to_string(), format!("$steps.create.response.body.{id_field}"));
                m.insert("result".to_string(), "$steps.read.response.body".to_string());
                m
            },
            steps: vec![create, read],
        },
        rationale,
    }
}

/// 取 JSON Schema 的 type 字段，缺省按 string 处理
fn json_type(schema: &SchemaRef) -> String {
    schema
        .json_schema
        .get("type")
        .and_then(|t| t.as_str())
        .unwrap_or("string")
        .to_string()
}

/// 生成文件名/tool 名用的安全字符串
fn sanitize_name(root: &str) -> String {
    let s: String = root
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() {
                c.to_ascii_lowercase()
            } else {
                '_'
            }
        })
        .collect();
    let s = s.trim_matches('_').to_string();
    if s.is_empty() {
        "resource".to_string()
    } else {
        s
    }
}
