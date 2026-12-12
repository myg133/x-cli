//! meta-skill 文档里 workflow 示例的可执行性守卫。
//!
//! 文档教 agent 写 DSL，写错了 agent 照抄必然失败，而这类错误不会让编译失败。
//! 这里把 `skills/x-cli-meta-skill/**/*.md` 里"看起来是完整 workflow"的 yaml 代码块
//! 逐个用 `parse_workflow_str` 过一遍——它内部会跑 `validate`，能抓住
//! 字段名错、类型错、动作三选一、when 文法、retry 范围、引用不存在等 schema 级问题。
//!
//! 只检查**完整**示例：块内同时有顶格的 `name:` 和 `steps:`。
//! 片段（只有 `steps:`）跳过——它们本来就不能单独运行。
//!
//! 不做的事：不校验 `endpoint` id 是否存在（示例用各种后端，没有统一 spec）。

use std::path::{Path, PathBuf};
use x_cli_core::parse_workflow_str;

/// 仓库根目录（`crates/x-cli-core` 往上两级）
fn repo_root() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("..")
        .join("..")
        .to_path_buf()
}

fn collect_markdown(dir: &Path, out: &mut Vec<PathBuf>) {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return;
    };
    for entry in entries.flatten() {
        let path = entry.path();
        if path.is_dir() {
            collect_markdown(&path, out);
        } else if path.extension().and_then(|e| e.to_str()) == Some("md") {
            out.push(path);
        }
    }
}

/// 抽出 ````yaml` 围栏里的代码块，附带块起始行号
fn yaml_blocks(text: &str) -> Vec<(usize, String)> {
    let mut blocks = Vec::new();
    let mut current: Option<(usize, String)> = None;
    for (idx, line) in text.lines().enumerate() {
        let trimmed = line.trim_start();
        if trimmed.starts_with("```") {
            match current.take() {
                Some(block) => blocks.push(block),
                None => {
                    let lang = trimmed.trim_start_matches("```").trim();
                    if lang == "yaml" || lang == "yml" {
                        current = Some((idx + 1, String::new()));
                    }
                }
            }
            continue;
        }
        if let Some((start, ref mut body)) = current {
            body.push_str(line);
            body.push('\n');
            let _ = start;
        }
    }
    blocks
}

/// 块内是否有顶格的 `name:` 与 `steps:`（= 一份完整 workflow，而不是片段）
fn is_complete_workflow(body: &str) -> bool {
    let mut has_name = false;
    let mut has_steps = false;
    for line in body.lines() {
        if line.starts_with("name:") {
            has_name = true;
        }
        if line.starts_with("steps:") {
            has_steps = true;
        }
    }
    has_name && has_steps
}

#[test]
fn doc_workflow_examples_parse() {
    let skills = repo_root().join("skills").join("x-cli-meta-skill");
    if !skills.is_dir() {
        // 脱离仓库时（比如单独发布这个 crate）没有文档可查，跳过
        return;
    }

    let mut files = Vec::new();
    collect_markdown(&skills, &mut files);
    assert!(!files.is_empty(), "没有找到任何 meta-skill 文档");

    let mut checked = 0;
    let mut failures = Vec::new();

    for path in &files {
        let Ok(text) = std::fs::read_to_string(path) else {
            continue;
        };
        let rel = path
            .strip_prefix(&skills)
            .unwrap_or(path)
            .display()
            .to_string();
        for (line_no, body) in yaml_blocks(&text) {
            if !is_complete_workflow(&body) {
                continue;
            }
            checked += 1;
            if let Err(e) = parse_workflow_str(&body) {
                failures.push(format!("{rel}:{line_no}\n    {e}"));
            }
        }
    }

    assert!(
        checked > 0,
        "文档里一个完整 workflow 示例都没抽到，围栏格式可能变了"
    );
    assert!(
        failures.is_empty(),
        "{} 个文档示例无法解析（agent 照抄会失败）：\n{}",
        failures.len(),
        failures.join("\n")
    );
}
