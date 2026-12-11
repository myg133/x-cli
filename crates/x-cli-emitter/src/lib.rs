//! x-cli-emitter: emitter 契约
//!
//! 只放两样东西：输出格式枚举 `SkillFormat` 与渲染器 trait `SkillEmitter`。
//! 具体渲染逻辑在各自的 crate 里（`x-cli-emitter-md` / `x-cli-emitter-mcp`），
//! 它们都只依赖这里，互不依赖。
//!
//! 这样"加一种输出格式"= 加一个 enum 变体 + 加一个 impl，不动 core / runtime。

#![warn(missing_docs)]

use anyhow::Result;
use async_trait::async_trait;
use std::path::Path;
use x_cli_core::ir::{ApiSpec, Workflow};

/// Skill 输出格式
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum SkillFormat {
    /// 默认：每个 endpoint / workflow 一份 markdown + SKILL.md 索引（适合人读、agent 参考）
    #[default]
    Markdown,
    /// Anthropic 风格：单 SKILL.md 含 frontmatter（描述何时用），不带分文件
    Anthropic,
    /// OpenAI function calling：单个 functions.json，含 tools 数组
    OpenAITools,
    /// MCP：`mcp-tools.json` + `mcp-server.json`，供 MCP 客户端加载。
    ///
    /// 由 `x-cli-emitter-mcp` 的 `McpEmitter` 实现；CLI 工具定义（`CliSpec`）
    /// 由该 emitter 自己持有，因为 trait 的通用签名里没有它。
    Mcp,
}

impl SkillFormat {
    /// 命令行输出里展示的格式标签
    pub fn label(self) -> &'static str {
        match self {
            SkillFormat::Markdown => "markdown",
            SkillFormat::Anthropic => "anthropic",
            SkillFormat::OpenAITools => "openai-tools",
            SkillFormat::Mcp => "mcp",
        }
    }
}

/// SkillEmitter trait — 不同输出格式各自实现
#[async_trait]
pub trait SkillEmitter {
    /// 把 IR 渲染到 out_dir
    async fn emit(
        &self,
        spec: &ApiSpec,
        workflows: &[Workflow],
        out_dir: &Path,
        format: SkillFormat,
    ) -> Result<()>;
}
