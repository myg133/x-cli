//! 条件表达式与 when / retry 校验的回归测试
//!
//! 表达式文法被刻意限制得很窄（不支持 && / || / 括号），这里的测试就是那条边界的守卫。

use x_cli_core::{compare, parse_condition, parse_operand, parse_workflow_str, CompareOp};

#[test]
fn parses_simple_condition() {
    let c = parse_condition("$steps.check.exec.exit_code != 0").expect("应能解析");
    assert_eq!(c.left, "$steps.check.exec.exit_code");
    assert_eq!(c.op, CompareOp::Ne);
    assert_eq!(c.right, "0");
}

#[test]
fn operator_inside_quotes_is_not_a_separator() {
    // 字符串里出现 `>` 不能被当成比较符
    let c = parse_condition(r#"$steps.a.response.body.name == "a>b""#).expect("应能解析");
    assert_eq!(c.op, CompareOp::Eq);
    assert_eq!(c.right, r#""a>b""#);
}

#[test]
fn rejects_condition_without_operator() {
    let err = parse_condition("$steps.a.response.body.ok").expect_err("缺比较符应报错");
    assert!(err.contains("缺少比较符"), "got: {err}");
}

#[test]
fn rejects_boolean_combinators() {
    let err = parse_condition("$steps.a.response.body.ok == true && $input.x == 1")
        .expect_err("不支持 &&");
    assert!(err.contains("不支持 &&"), "got: {err}");
}

#[test]
fn compares_numbers_including_numeric_strings() {
    // 后端经常把数字放在字符串里，这里允许隐式转数字
    assert!(compare(
        &serde_json::json!("5"),
        CompareOp::Gt,
        &serde_json::json!(3)
    )
    .expect("数字比较"));
    assert!(compare(&serde_json::json!(3), CompareOp::Le, &serde_json::json!(3)).expect("相等"));
    assert!(!compare(&serde_json::json!(3), CompareOp::Ne, &serde_json::json!(3)).expect("相等"));
}

#[test]
fn ordering_on_non_numbers_is_rejected() {
    let err = compare(
        &serde_json::json!("abc"),
        CompareOp::Gt,
        &serde_json::json!("abd"),
    )
    .expect_err("非数字不应支持顺序比较");
    assert!(err.contains("只适用于数字比较"), "got: {err}");
}

#[test]
fn equality_on_strings_and_bools() {
    assert!(compare(
        &serde_json::json!("abc"),
        CompareOp::Eq,
        &serde_json::json!("abc")
    )
    .expect("字符串相等"));
    assert!(compare(
        &serde_json::json!(true),
        CompareOp::Eq,
        &parse_operand("true")
    )
    .expect("布尔相等"));
}

#[test]
fn operand_parsing_handles_literals() {
    assert_eq!(parse_operand("42"), serde_json::json!(42));
    assert_eq!(parse_operand("true"), serde_json::json!(true));
    assert_eq!(parse_operand("\"hi\""), serde_json::json!("hi"));
    assert_eq!(parse_operand("bare"), serde_json::json!("bare"));
    // 引用原样返回，交给调用方解析
    assert_eq!(
        parse_operand("$input.mode"),
        serde_json::json!("$input.mode")
    );
}

// ───────────────────── workflow 级校验 ─────────────────────

#[test]
fn when_referencing_unknown_step_is_rejected() {
    let yaml = r#"
name: bad-when
steps:
  - name: a
    endpoint: x__get__x
    when: "$steps.ghost.exec.exit_code != 0"
"#;
    let err = parse_workflow_str(yaml).expect_err("when 引用未知步骤应被拒绝");
    let msg = err.to_string();
    assert!(msg.contains("引用了未定义的步骤"), "got: {msg}");
}

#[test]
fn when_with_invalid_syntax_is_rejected() {
    let yaml = r#"
name: bad-when-syntax
steps:
  - name: a
    endpoint: x__get__x
    when: "$steps.a.response.body.ok"
"#;
    let err = parse_workflow_str(yaml).expect_err("when 语法错误应被拒绝");
    assert!(err.to_string().contains("when 无效"), "got: {err}");
}

#[test]
fn retry_bounds_are_enforced() {
    let too_many = r#"
name: retry-too-many
steps:
  - name: a
    endpoint: x__get__x
    retry:
      attempts: 11
"#;
    let err = parse_workflow_str(too_many).expect_err("attempts 上限应被拒绝");
    assert!(err.to_string().contains("1..=10"), "got: {err}");

    let zero = r#"
name: retry-zero
steps:
  - name: a
    endpoint: x__get__x
    retry:
      attempts: 0
"#;
    let err = parse_workflow_str(zero).expect_err("attempts 下限应被拒绝");
    assert!(err.to_string().contains("1..=10"), "got: {err}");
}

#[test]
fn when_and_retry_round_trip() {
    let yaml = r#"
name: rt
steps:
  - name: a
    endpoint: x__get__x
  - name: b
    endpoint: y__get__y
    depends_on: [a]
    when: "$steps.a.response.body.ok == true"
    retry:
      attempts: 2
      backoff_ms: 100
"#;
    let wf = parse_workflow_str(yaml).expect("应能解析");
    let out = serde_yaml::to_string(&wf).expect("应能序列化");
    let back = parse_workflow_str(&out).expect("序列化后应能再解析");
    assert_eq!(
        back.steps[1].when.as_deref(),
        Some("$steps.a.response.body.ok == true")
    );
    let retry = back.steps[1].retry.as_ref().expect("retry 应保留");
    assert_eq!(retry.attempts, 2);
    assert_eq!(retry.backoff_ms, 100);
}
