//! 条件表达式（step 级 `when`）
//!
//! 文法被刻意限制得非常窄：`<引用> <比较符> <字面量或引用>`
//!
//! - 引用：`$steps.<name>.<path>` 或 `$input.<name>`
//! - 比较符：`==` `!=` `>` `<` `>=` `<=`
//! - 字面量：数字、`true`/`false`、带引号的字符串、裸词（按字符串处理）
//!
//! **不支持** `&&` / `||` / 括号 / 函数调用。这不是要做一个脚本引擎：
//! 条件越复杂，越应该拆成独立的 step 用 `allow_failure` + 判断退出码来表达。
//! 把表达式语言做大，等于把 workflow 变成一门没人调得动的编程语言。

/// 比较运算符
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CompareOp {
    /// `==`
    Eq,
    /// `!=`
    Ne,
    /// `>`
    Gt,
    /// `<`
    Lt,
    /// `>=`
    Ge,
    /// `<=`
    Le,
}

impl CompareOp {
    fn as_str(self) -> &'static str {
        match self {
            CompareOp::Eq => "==",
            CompareOp::Ne => "!=",
            CompareOp::Gt => ">",
            CompareOp::Lt => "<",
            CompareOp::Ge => ">=",
            CompareOp::Le => "<=",
        }
    }

    fn is_order(&self) -> bool {
        matches!(
            self,
            CompareOp::Gt | CompareOp::Lt | CompareOp::Ge | CompareOp::Le
        )
    }
}

/// 解析后的条件
#[derive(Debug, Clone)]
pub struct Condition {
    /// 左侧（引用表达式，原样保留，由调用方解析）
    pub left: String,
    /// 比较符
    pub op: CompareOp,
    /// 右侧（引用表达式或字面量，原样保留）
    pub right: String,
}

/// 解析 `when` 字符串
pub fn parse_condition(raw: &str) -> Result<Condition, String> {
    let s = raw.trim();
    if s.is_empty() {
        return Err("when 不能为空".to_string());
    }

    let (idx, op) = find_operator(s)
        .ok_or_else(|| format!("when 缺少比较符（支持 == != > < >= <=）：`{raw}`"))?;

    let left = s[..idx].trim().to_string();
    let right = s[idx + op.as_str().len()..].trim().to_string();

    if left.is_empty() {
        return Err(format!("when 左侧为空：`{raw}`"));
    }
    if right.is_empty() {
        return Err(format!("when 右侧为空：`{raw}`"));
    }
    if right.contains('&') || right.contains('|') {
        return Err("when 不支持 && / ||，请拆成独立步骤".to_string());
    }

    Ok(Condition { left, op, right })
}

/// 在字符串里找第一个顶层运算符（跳过引号内的内容，优先匹配两字符运算符）
fn find_operator(s: &str) -> Option<(usize, CompareOp)> {
    let bytes = s.as_bytes();
    let mut in_quote: Option<u8> = None;
    let mut i = 0;
    while i < bytes.len() {
        let b = bytes[i];
        if let Some(q) = in_quote {
            if b == q {
                in_quote = None;
            }
            i += 1;
            continue;
        }
        if b == b'"' || b == b'\'' {
            in_quote = Some(b);
            i += 1;
            continue;
        }
        // 两字符优先
        if i + 1 < bytes.len() {
            let two = &s[i..i + 2];
            let op = match two {
                "==" => Some(CompareOp::Eq),
                "!=" => Some(CompareOp::Ne),
                ">=" => Some(CompareOp::Ge),
                "<=" => Some(CompareOp::Le),
                _ => None,
            };
            if let Some(op) = op {
                return Some((i, op));
            }
        }
        match b {
            b'>' => return Some((i, CompareOp::Gt)),
            b'<' => return Some((i, CompareOp::Lt)),
            _ => {}
        }
        i += 1;
    }
    None
}

/// 把右侧的字面量解析成 JSON 值
///
/// 引用（以 `$` 开头）原样返回，由调用方解析成实际值。
pub fn parse_operand(raw: &str) -> serde_json::Value {
    let s = raw.trim();
    if s.starts_with('$') {
        return serde_json::Value::String(s.to_string());
    }
    if s == "true" {
        return serde_json::Value::Bool(true);
    }
    if s == "false" {
        return serde_json::Value::Bool(false);
    }
    if let Ok(i) = s.parse::<i64>() {
        return serde_json::Value::from(i);
    }
    if let Ok(f) = s.parse::<f64>() {
        return serde_json::Value::from(f);
    }
    // 去掉成对引号
    let unquoted = s
        .strip_prefix('"')
        .and_then(|x| x.strip_suffix('"'))
        .or_else(|| s.strip_prefix('\'').and_then(|x| x.strip_suffix('\'')))
        .unwrap_or(s);
    serde_json::Value::String(unquoted.to_string())
}

/// 比较两个已解析的值
///
/// 规则刻意保守：
/// - 两侧都是数字 → 按数字比较
/// - 两侧都是布尔 → 只允许 `==` / `!=`
/// - 其余情况 → 只允许 `==` / `!=`，按字符串比较
///
/// 顺序比较（`>` `<` 等）只对数字成立，避免出现 `"9" > "10"` 这种反直觉结果。
pub fn compare(
    left: &serde_json::Value,
    op: CompareOp,
    right: &serde_json::Value,
) -> Result<bool, String> {
    let as_num = |v: &serde_json::Value| -> Option<f64> {
        match v {
            serde_json::Value::Number(n) => n.as_f64(),
            serde_json::Value::String(s) => s.trim().parse::<f64>().ok(),
            _ => None,
        }
    };

    if let (Some(a), Some(b)) = (as_num(left), as_num(right)) {
        return Ok(match op {
            CompareOp::Eq => (a - b).abs() < f64::EPSILON,
            CompareOp::Ne => (a - b).abs() >= f64::EPSILON,
            CompareOp::Gt => a > b,
            CompareOp::Lt => a < b,
            CompareOp::Ge => a >= b,
            CompareOp::Le => a <= b,
        });
    }

    if op.is_order() {
        return Err(format!(
            "`{}` 只适用于数字比较，实际是 `{left}` 与 `{right}`",
            op.as_str()
        ));
    }

    let a = stringify(left);
    let b = stringify(right);
    Ok(match op {
        CompareOp::Eq => a == b,
        CompareOp::Ne => a != b,
        _ => unreachable!("顺序比较已在上面处理"),
    })
}

fn stringify(v: &serde_json::Value) -> String {
    match v {
        serde_json::Value::String(s) => s.clone(),
        other => other.to_string(),
    }
}
