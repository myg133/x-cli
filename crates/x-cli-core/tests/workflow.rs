//! workflow.yaml 解析的回归测试

use x_cli_core::{parse_workflow_str, validate_workflows, InputRef, StepInputs, Workflow};

const SIMPLE: &str = r#"
name: 简单两步工作流
description: |
  第一步创建，第二步读。
inputs:
  - name: petId
    type: string
    description: 宠物 ID
steps:
  - name: create
    description: 创建宠物
    endpoint: pet__post__pets
    inputs:
      body:
        name: "fluffy"
        tag: "$input.petId"
  - name: read
    description: 读宠物
    endpoint: pet__get__pets_petId
    inputs:
      path_params:
        petId: "$steps.create.response.body.id"
"#;

#[test]
fn parse_basic_workflow() {
    let wf = parse_workflow_str(SIMPLE).expect("parse");
    assert_eq!(wf.name, "简单两步工作流");
    assert_eq!(wf.steps.len(), 2);
    assert_eq!(wf.steps[0].name, "create");
    assert_eq!(wf.steps[1].name, "read");
    assert_eq!(wf.inputs.len(), 1);
    assert_eq!(wf.inputs[0].name, "petId");
}

#[test]
fn step_inputs_resolve_correctly() {
    let wf = parse_workflow_str(SIMPLE).expect("parse");
    let create = &wf.steps[0];
    let create_body = &create.inputs.body;
    let pet_id_ref = InputRef::parse(create_body.get("tag").expect("tag"));
    assert!(matches!(pet_id_ref, InputRef::Input(ref n) if n == "petId"));

    let read = &wf.steps[1];
    let path = read.inputs.path_params.get("petId").expect("petId path");
    let parsed = InputRef::parse(path);
    match parsed {
        InputRef::StepOutput { step, path } => {
            assert_eq!(step, "create");
            assert_eq!(path, vec!["response", "body", "id"]);
        }
        _ => panic!("expected StepOutput, got {parsed:?}"),
    }
}

#[test]
fn static_value_passes_through() {
    let wf = parse_workflow_str(SIMPLE).expect("parse");
    let name_ref = InputRef::parse(wf.steps[0].inputs.body.get("name").expect("name"));
    assert!(matches!(name_ref, InputRef::Static(ref s) if s == "fluffy"));
}

#[test]
fn duplicate_step_name_is_rejected() {
    let yaml = r#"
name: dup
steps:
  - name: a
    endpoint: x__get__x
  - name: a
    endpoint: y__get__y
"#;
    let err = parse_workflow_str(yaml).expect_err("should fail");
    assert!(err.to_string().contains("not unique"));
}

#[test]
fn unknown_step_reference_is_rejected() {
    let yaml = r#"
name: bad-ref
steps:
  - name: a
    endpoint: x__get__x
    inputs:
      path_params:
        foo: "$steps.nonexistent.response.body.id"
"#;
    let err = parse_workflow_str(yaml).expect_err("should fail");
    assert!(err.to_string().contains("unknown step"));
}

#[test]
fn workflow_serializes_back() {
    let wf = parse_workflow_str(SIMPLE).expect("parse");
    let json = serde_json::to_string(&wf).expect("serialize");
    let back: Workflow = serde_json::from_str(&json).expect("deserialize");
    assert_eq!(back.steps.len(), 2);
}

#[test]
fn empty_inputs_workflow_parses() {
    let yaml = r#"
name: minimal
steps:
  - name: ping
    endpoint: any__get__anything
"#;
    let wf = parse_workflow_str(yaml).expect("parse");
    assert_eq!(wf.steps.len(), 1);
    assert!(wf.inputs.is_empty());
    let s: &StepInputs = &wf.steps[0].inputs;
    assert!(s.path_params.is_empty());
}

// ─────────────── F 阶段：depends_on + DAG ───────────────

#[test]
fn depends_on_parses_when_provided() {
    let yaml = r#"
name: with-deps
steps:
  - name: a
    endpoint: x__get__x
  - name: b
    endpoint: y__get__y
    depends_on: [a]
"#;
    let wf = parse_workflow_str(yaml).expect("parse");
    assert!(wf.steps[0].depends_on.is_empty());
    assert_eq!(wf.steps[1].depends_on, vec!["a".to_string()]);
}

#[test]
fn depends_on_unknown_step_rejected() {
    let yaml = r#"
name: bad
steps:
  - name: a
    endpoint: x__get__x
    depends_on: [nonexistent]
"#;
    let err = parse_workflow_str(yaml).expect_err("should fail");
    assert!(err.to_string().contains("unknown step"));
}

#[test]
fn depends_on_self_rejected() {
    let yaml = r#"
name: self
steps:
  - name: a
    endpoint: x__get__x
    depends_on: [a]
"#;
    let err = parse_workflow_str(yaml).expect_err("should fail");
    assert!(err.to_string().contains("depends on itself"));
}

#[test]
fn cycle_in_depends_on_rejected() {
    // a → b → a 环
    let yaml = r#"
name: cycle
steps:
  - name: a
    endpoint: x__get__x
    depends_on: [b]
  - name: b
    endpoint: y__get__y
    depends_on: [a]
"#;
    let err = parse_workflow_str(yaml).expect_err("should fail");
    assert!(err.to_string().contains("cycle"));
}

#[test]
fn no_depends_on_keeps_array_order_implicitly() {
    // 无 depends_on 也能引用前一步输出（隐式按数组顺序）
    let yaml = r#"
name: implicit
steps:
  - name: a
    endpoint: x__get__x
  - name: b
    endpoint: y__get__y
    inputs:
      path_params:
        id: "$steps.a.response.body.id"
"#;
    parse_workflow_str(yaml).expect("should parse (implicit order)");
}

// ───────────────────── 进程步骤（command）的校验 ─────────────────────

#[test]
fn exec_step_parses_and_defaults() {
    let yaml = r#"
name: exec-ok
steps:
  - name: run
    command: ["rustc", "--version"]
    allow_failure: true
"#;
    let wf = parse_workflow_str(yaml).expect("exec 步骤应能解析");
    let step = &wf.steps[0];
    assert_eq!(step.kind(), "exec");
    assert!(!step.is_http());
    assert_eq!(
        step.command.as_deref(),
        Some(&["rustc".to_string(), "--version".to_string()][..])
    );
    assert!(step.allow_failure);
    assert_eq!(step.timeout_secs, None);
}

#[test]
fn step_with_both_endpoint_and_command_is_rejected() {
    let yaml = r#"
name: both
steps:
  - name: bad
    endpoint: x__get__x
    command: ["echo", "hi"]
"#;
    let err = parse_workflow_str(yaml).expect_err("不允许同时设置 endpoint 与 command");
    let msg = err.to_string();
    assert!(msg.contains("必须且只能设置"), "got: {msg}");
}

#[test]
fn step_without_action_is_rejected() {
    let yaml = r#"
name: neither
steps:
  - name: bad
    inputs:
      body:
        a: "b"
"#;
    let err = parse_workflow_str(yaml).expect_err("必须设置 endpoint 或 command");
    let msg = err.to_string();
    assert!(msg.contains("必须且只能设置"), "got: {msg}");
}

#[test]
fn exec_step_rejects_http_inputs() {
    let yaml = r#"
name: exec-with-inputs
steps:
  - name: bad
    command: ["echo", "hi"]
    inputs:
      query:
        a: "b"
"#;
    let err = parse_workflow_str(yaml).expect_err("进程步骤不支持 inputs");
    let msg = err.to_string();
    assert!(msg.contains("不支持 inputs"), "got: {msg}");
}

#[test]
fn exec_step_rejects_empty_command() {
    let yaml = r#"
name: empty-cmd
steps:
  - name: bad
    command: []
"#;
    let err = parse_workflow_str(yaml).expect_err("command 不能为空");
    let msg = err.to_string();
    assert!(msg.contains("command 不能为空"), "got: {msg}");
}

#[test]
fn exec_step_rejects_unknown_step_reference_in_command() {
    let yaml = r#"
name: bad-ref
steps:
  - name: a
    command: ["echo", "$steps.ghost.exec.stdout"]
"#;
    let err = parse_workflow_str(yaml).expect_err("command 里的未知步骤引用应被拒绝");
    let msg = err.to_string();
    assert!(
        msg.contains("unknown step `ghost`") || msg.contains("ghost"),
        "got: {msg}"
    );
}

// ───────────────────── 输入输出语义化 ─────────────────────

#[test]
fn rich_input_fields_parse_with_expected_required_semantics() {
    let yaml = r#"
name: rich-inputs
inputs:
  - name: mode
    type: string
    enum: ["fast", "slow"]
    required: true
  - name: note
    type: string
    schema:
      maxLength: 20
  - name: with_default
    type: string
    default: "x"
steps:
  - name: s1
    endpoint: x__get__x
"#;
    let wf = parse_workflow_str(yaml).expect("应能解析");

    let mode = &wf.inputs[0];
    assert_eq!(
        mode.r#enum.as_deref(),
        Some(&["fast".to_string(), "slow".to_string()][..])
    );
    assert!(mode.is_required(), "显式 required: true 应生效");

    let note = &wf.inputs[1];
    assert_eq!(
        note.schema
            .as_ref()
            .and_then(|s| s.get("maxLength"))
            .and_then(|v| v.as_u64()),
        Some(20)
    );
    assert!(note.is_required(), "没有 default 时默认必填");

    let with_default = &wf.inputs[2];
    assert!(
        !with_default.is_required(),
        "有 default 时默认非必填（历史语义）"
    );
}

#[test]
fn outputs_projection_parses() {
    let yaml = r#"
name: with-outputs
steps:
  - name: s1
    endpoint: x__get__x
outputs:
  the_id: "$steps.s1.response.body.id"
  static_note: "done"
"#;
    let wf = parse_workflow_str(yaml).expect("应能解析");
    assert_eq!(
        wf.outputs.get("the_id").map(String::as_str),
        Some("$steps.s1.response.body.id")
    );
    assert_eq!(
        wf.outputs.get("static_note").map(String::as_str),
        Some("done")
    );
}

#[test]
fn outputs_referencing_unknown_step_is_rejected() {
    let yaml = r#"
name: bad-outputs
steps:
  - name: s1
    endpoint: x__get__x
outputs:
  the_id: "$steps.ghost.response.body.id"
"#;
    let err = parse_workflow_str(yaml).expect_err("outputs 引用未知步骤应被拒绝");
    let msg = err.to_string();
    assert!(msg.contains("引用了未定义的步骤"), "got: {msg}");
}

// ───────────────────── 嵌套 workflow ─────────────────────

fn wf(yaml: &str) -> Workflow {
    parse_workflow_str(yaml).expect("parse workflow")
}

#[test]
fn nested_step_parses_with_input_mapping() {
    let w = wf(r#"
name: parent
steps:
  - name: call
    workflow: child
    with:
      msg: "$input.hello"
"#);
    let step = &w.steps[0];
    assert_eq!(step.kind(), "workflow");
    assert_eq!(step.workflow.as_deref(), Some("child"));
    assert_eq!(
        step.with.get("msg").map(String::as_str),
        Some("$input.hello")
    );
}

#[test]
fn nested_step_rejects_http_inputs() {
    let err = parse_workflow_str(
        r#"
name: bad
steps:
  - name: call
    workflow: child
    inputs:
      body:
        a: "b"
"#,
    )
    .expect_err("嵌套步骤不支持 inputs");
    assert!(err.to_string().contains("with"), "got: {err}");
}

#[test]
fn with_on_non_workflow_step_is_rejected() {
    let err = parse_workflow_str(
        r#"
name: bad-with
steps:
  - name: a
    endpoint: x__get__x
    with:
      k: "v"
"#,
    )
    .expect_err("with 只用于嵌套步骤");
    assert!(err.to_string().contains("with"), "got: {err}");
}

#[test]
fn validate_workflows_rejects_unknown_target() {
    let parent = wf(r#"
name: parent
steps:
  - name: call
    workflow: missing-child
"#);
    let err = validate_workflows(&[parent]).expect_err("引用不存在的 workflow 应被拒绝");
    assert!(err.to_string().contains("不存在的 workflow"), "got: {err}");
}

#[test]
fn validate_workflows_rejects_cycle() {
    let a = wf(r#"
name: a
steps:
  - name: to_b
    workflow: b
"#);
    let b = wf(r#"
name: b
steps:
  - name: to_a
    workflow: a
"#);
    let err = validate_workflows(&[a, b]).expect_err("成环应被拒绝");
    assert!(err.to_string().contains("成环"), "got: {err}");
}

#[test]
fn validate_workflows_rejects_too_deep_nesting() {
    let mut list: Vec<Workflow> = Vec::new();
    for i in 0..10 {
        let yaml = if i == 9 {
            format!("name: wf{i}\nsteps:\n  - name: leaf\n    command: [\"echo\", \"x\"]\n")
        } else {
            format!(
                "name: wf{i}\nsteps:\n  - name: next\n    workflow: wf{}\n",
                i + 1
            )
        };
        list.push(wf(&yaml));
    }
    let err = validate_workflows(&list).expect_err("嵌套过深应被拒绝");
    assert!(err.to_string().contains("嵌套深度"), "got: {err}");
}

#[test]
fn validate_workflows_accepts_acyclic_chain() {
    let parent = wf(r#"
name: parent
steps:
  - name: call
    workflow: child
"#);
    let child = wf(r#"
name: child
steps:
  - name: leaf
    command: ["echo", "x"]
"#);
    validate_workflows(&[parent, child]).expect("无环应通过");
}
