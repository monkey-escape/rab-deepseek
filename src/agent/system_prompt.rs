/// System prompt construction.
///
/// Mirrors pi's `buildSystemPrompt()` in system-prompt.ts.
///
/// Layers (in order):
/// 1. Default prompt (tool announcements + guidelines) — replaced if custom_prompt is set
/// 2. Append prompt (always appended, whether custom or default)
/// 3. Project context (<project_context> wrapping AGENTS.md/CLAUDE.md files)
/// 4. Skills (<available_skills> XML block)
/// 5. Current date + working directory (always last)
use crate::agent::context_files::ContextFile;
use yoagent::skills::SkillSet;

use std::path::Path;

/// A one-line description of a tool for the "Available tools" section.
/// Uses prompt_snippet() when available, falling back to description().
#[derive(Debug, Clone)]
pub struct ToolSnippet {
    pub name: String,
    pub description: String,
}

impl ToolSnippet {}

/// Builder for constructing the full system prompt.
#[derive(Debug, Default)]
pub struct SystemPromptBuilder {
    /// Tool one-liners for "Available tools" section.
    tool_snippets: Vec<ToolSnippet>,
    /// Extra guideline bullets beyond the standard ones.
    guidelines: Vec<String>,
    /// Context files (AGENTS.md / CLAUDE.md) wrapped in `<project_context>`.
    context_files: Vec<ContextFile>,
    /// Skills formatted as `<available_skills>` XML.
    skills: SkillSet,
    /// Whether the `read` tool is available (controls whether skills section is shown).
    has_read_tool: bool,
    /// Custom system prompt (replaces default). From SYSTEM.md or `--system-prompt`.
    custom_prompt: Option<String>,
    /// Text to append to the system prompt. From APPEND_SYSTEM.md or `--append-system-prompt`.
    append_prompt: Option<String>,
    /// Terminology block (`<terminology>...</terminology>`), injected before
    /// the session timestamp so vocabulary stays inside the cached prefix.
    terminology: Option<String>,
    /// Pinned memory block (`<memory>...</memory>`), injected before the
    /// session timestamp so it stays inside the cached prompt prefix.
    memory_block: Option<String>,
    /// Non-pinned memory index (`<memory-index>...`), also inside the
    /// cached prefix; details are fetched on demand with the `memory` tool.
    memory_index: Option<String>,
    /// Working directory.
    cwd: Option<String>,
    /// Frozen session creation timestamp (RFC 3339, verbatim from the
    /// session metadata); defaults to local now when unset. Callers pass
    /// the underlying session timestamp so resumed sessions keep a
    /// byte-stable prompt prefix for DeepSeek prefix caching.
    started_at: Option<String>,
}

impl SystemPromptBuilder {
    pub fn new() -> Self {
        Self {
            has_read_tool: true,
            ..Default::default()
        }
    }

    pub fn tool_snippets(mut self, snippets: Vec<ToolSnippet>) -> Self {
        self.tool_snippets = snippets;
        self
    }

    pub fn guidelines(mut self, guidelines: Vec<String>) -> Self {
        self.guidelines = guidelines;
        self
    }

    pub fn context_files(mut self, files: Vec<ContextFile>) -> Self {
        self.context_files = files;
        self
    }

    pub fn skills(mut self, skills: SkillSet) -> Self {
        self.skills = skills;
        self
    }

    pub fn has_read_tool(mut self, has: bool) -> Self {
        self.has_read_tool = has;
        self
    }

    /// Terminology block; `None` or empty omits the section.
    pub fn terminology(mut self, block: Option<String>) -> Self {
        self.terminology = block;
        self
    }

    /// Pinned memory block; `None` or empty omits the section.
    pub fn memory(mut self, block: Option<String>) -> Self {
        self.memory_block = block;
        self
    }

    pub fn memory_index(mut self, block: Option<String>) -> Self {
        self.memory_index = block;
        self
    }

    pub fn custom_prompt(mut self, prompt: Option<String>) -> Self {
        self.custom_prompt = prompt;
        self
    }

    pub fn append_prompt(mut self, prompt: Option<String>) -> Self {
        self.append_prompt = prompt;
        self
    }

    pub fn cwd(mut self, cwd: &Path) -> Self {
        self.cwd = Some(cwd.to_string_lossy().replace('\\', "/"));
        self
    }

    pub fn started_at(mut self, started_at: Option<String>) -> Self {
        self.started_at = started_at;
        self
    }

    /// Build the final system prompt string.
    pub fn build(&self) -> String {
        let started_at = self.started_at.clone().unwrap_or_else(|| {
            chrono::Local::now()
                .format("%Y-%m-%dT%H:%M:%S%:z")
                .to_string()
        });
        let prompt_cwd = self.cwd.clone().unwrap_or_else(|| String::from("/unknown"));

        // ── 1. Default or custom prompt ────────────────────────────
        let mut prompt = if let Some(ref custom) = self.custom_prompt {
            // Custom prompt replaces default entirely
            custom.clone()
        } else {
            self.build_default_prompt()
        };

        // ── 2. Append prompt ──────────────────────────────────────
        if let Some(ref append) = self.append_prompt
            && !append.is_empty()
        {
            prompt.push('\n');
            prompt.push('\n');
            prompt.push_str(append);
        }

        // ── 3. Project context (AGENTS.md / CLAUDE.md) ────────────
        if !self.context_files.is_empty() {
            prompt.push_str("\n\n<project_context>\n\n");
            prompt.push_str("项目专属指令与准则：\n\n");

            for cf in &self.context_files {
                let path_str = cf.path.to_string_lossy();
                prompt.push_str(&format!(
                    "<project_instructions path=\"{}\">\n{}\n</project_instructions>\n\n",
                    path_str, cf.content
                ));
            }

            prompt.push_str("</project_context>\n");
        }

        // ── 4. Skills ─────────────────────────────────────────────
        // Pi-compatible: only show skills section if read tool is available
        // (skills are loaded via read tool by the model).
        if self.has_read_tool && !self.skills.is_empty() {
            prompt.push_str("\n\n以下技能为特定任务提供专属指令。\n");
            prompt.push_str("任务与技能描述匹配时，请读取完整的技能文件。\n");
            prompt.push_str(
                "技能文件中引用相对路径时，请以技能所在目录（SKILL.md 的父目录，或该路径的 dirname）为基准解析，并在工具命令中使用解析后的绝对路径。\n",
            );
            prompt.push('\n');
            prompt.push_str(&self.skills.format_for_prompt());
        }

        // ── 5. Terminology and pinned memory (stable prefix, before timestamp) ─
        if let Some(ref block) = self.terminology
            && !block.is_empty()
        {
            prompt.push_str("\n\n");
            prompt.push_str(block);
        }
        if let Some(ref block) = self.memory_block
            && !block.is_empty()
        {
            prompt.push_str("\n\n");
            prompt.push_str(block);
        }
        if let Some(ref block) = self.memory_index
            && !block.is_empty()
        {
            prompt.push_str("\n\n");
            prompt.push_str(block);
        }

        // ── 6. Date and working directory ─────────────────────────
        prompt.push_str(&format!("\n会话创建时间：{}", started_at));
        prompt.push_str(&format!("\n当前工作目录：{}", prompt_cwd));

        prompt
    }

    /// Build the default system prompt (used when no custom_prompt is set).
    fn build_default_prompt(&self) -> String {
        let mut prompt = String::new();

        // Identity: the built-in coder core (original layer). Stack-agnostic;
        // project conventions live in AGENTS.md and skills.
        prompt.push_str(
            "你是 coder，运行在 rab 中的编程代理。\
             只处理编程相关任务，以修改和验证代码为交付物。\n\n",
        );

        // Available tools
        prompt.push_str("可用工具：\n");
        if self.tool_snippets.is_empty() {
            prompt.push_str("（无）\n");
        } else {
            for snippet in &self.tool_snippets {
                prompt.push_str(&format!("- {}: {}\n", snippet.name, snippet.description));
            }
        }

        // Custom tools note
        prompt.push_str("\n除上述工具外，项目可能还提供其他自定义工具。\n");

        // Core working principles (stable prefix, no timestamps/emoji).
        prompt.push_str("\n工作准则：\n");
        for principle in [
            "先读懂再动手：修改前先读相关文件、调用方和测试，确认影响面。",
            "最小改动：只改与任务直接相关的代码，不顺手重构、不扩大范围。",
            "小步验证：每次改动保持可运行，完成后运行项目的格式化、类型检查与测试。",
            "事实优先：不确定就查代码或文档，不臆造 API、路径和行为。",
            "如实汇报：失败、跳过、未验证的部分直接说明，不以推测代替结果。",
            "保留可逆：删除或覆盖前先确认，不确定的操作先给方案再执行。",
            "先方案后代码：非平凡任务先说明思路和影响范围，再实施。",
            "输出克制：只给结论和必要信息，不复述原文，不使用表情符号。",
            "术语：遇到未列出的缩写或多义词，先查 <terminology> 块、项目文档和本地 --help；仍不能确定且影响操作时先问用户。只有需要外部事实时才使用 web_fetch，抓取内容不自动写回术语表或记忆。",
            "记忆只记录编码、架构设计与技术思想相关事实（coding-preference / coding-environment / coding-workflow / project-knowledge / tooling）；个人生活、健康、关系、财务、秘密或通用百科内容会被拒绝。",
        ] {
            prompt.push_str("- ");
            prompt.push_str(principle);
            prompt.push('\n');
        }

        // Environment-specific and extension-provided guidelines.
        let has_bash = self.tool_snippets.iter().any(|t| t.name == "bash");
        let has_grep = self.tool_snippets.iter().any(|t| t.name == "grep");
        let has_find = self.tool_snippets.iter().any(|t| t.name == "find");
        let has_ls = self.tool_snippets.iter().any(|t| t.name == "ls");

        if has_bash && !has_grep && !has_find && !has_ls {
            prompt.push_str("- 使用 zsh（经由 bash 工具）执行文件操作，如 ls、rg、find\n");
        }

        for guideline in &self.guidelines {
            let trimmed = guideline.trim();
            if !trimmed.is_empty() {
                prompt.push_str(&format!("- {}\n", trimmed));
            }
        }

        prompt.push_str(
            "- 思考过程、说明、注释和总结统一使用简体中文；代码标识符、API 路径与数据库字段保持原有命名，不随意翻译\n",
        );
        prompt.push_str("- 处理文件时明确显示文件路径\n");

        prompt
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::agent::context_files::ContextFile;

    fn make_snippet(name: &str, desc: &str) -> ToolSnippet {
        ToolSnippet {
            name: name.to_string(),
            description: desc.to_string(),
        }
    }

    #[test]
    fn test_default_prompt_has_tools_and_guidelines() {
        let prompt = SystemPromptBuilder::new()
            .tool_snippets(vec![
                make_snippet("read", "Read file contents"),
                make_snippet("bash", "Execute bash commands"),
            ])
            .guidelines(vec!["Use careful paths".to_string()])
            .build();

        assert!(prompt.contains("你是 coder"));
        assert!(prompt.contains("read: Read file contents"));
        assert!(prompt.contains("bash: Execute bash commands"));
        assert!(prompt.contains("Use careful paths"));
        assert!(prompt.contains("工作准则："));
        assert!(prompt.contains("不使用表情符号"));
        assert!(prompt.contains("统一使用简体中文"));
        assert!(prompt.contains("会话创建时间："));
        assert!(prompt.contains("当前工作目录："));
    }

    #[test]
    fn test_coder_core_principles_are_complete() {
        let prompt = SystemPromptBuilder::new().build();
        // Identity and scope
        assert!(prompt.starts_with("你是 coder"));
        assert!(prompt.contains("只处理编程相关任务"));
        // All core principles are present and stable.
        for principle in [
            "先读懂再动手",
            "最小改动",
            "小步验证",
            "事实优先",
            "如实汇报",
            "保留可逆",
            "先方案后代码",
            "输出克制",
        ] {
            assert!(prompt.contains(principle), "missing principle: {principle}");
        }
        assert!(prompt.matches("\n- ").count() >= 8);
    }

    #[test]
    fn test_custom_prompt_replaces_default() {
        let prompt = SystemPromptBuilder::new()
            .custom_prompt(Some("You are a custom agent.".to_string()))
            .tool_snippets(vec![make_snippet("read", "Read files")])
            .build();

        // Custom prompt replaces default
        assert!(prompt.contains("You are a custom agent."));
        assert!(!prompt.contains("你是 coder"));
        assert!(!prompt.contains("可用工具："));
        // But context and date still appended
        assert!(prompt.contains("会话创建时间："));
    }

    #[test]
    fn test_append_prompt() {
        let prompt = SystemPromptBuilder::new()
            .append_prompt(Some("Additional instructions.".to_string()))
            .build();

        assert!(prompt.contains("Additional instructions."));
    }

    #[test]
    fn test_terminology_sits_before_memory_and_timestamp() {
        let prompt = SystemPromptBuilder::new()
            .terminology(Some(
                "<terminology>\n- coder：rab 的内置编码代理\n</terminology>".to_string(),
            ))
            .memory(Some("<memory>\n- pinned\n</memory>".to_string()))
            .build();
        // 默认提示词也会提到 `<terminology>`，这里用注入块独有的内容定位，
        // 否则断言可能匹配到规则文本而失去顺序校验意义。
        let terminology = prompt
            .find("rab 的内置编码代理")
            .expect("terminology block");
        let memory = prompt.find("<memory>").expect("memory block");
        let ts = prompt.find("会话创建时间：").expect("timestamp");
        assert!(terminology < memory && memory < ts);
    }

    #[test]
    fn test_default_prompt_has_terminology_and_memory_gate_rules() {
        let prompt = SystemPromptBuilder::new().build();
        assert!(prompt.contains("<terminology>"));
        assert!(prompt.contains("web_fetch"));
        assert!(prompt.contains("coding-preference"));
        assert!(prompt.contains("个人生活、健康、关系、财务、秘密或通用百科内容会被拒绝"));
    }

    #[test]
    fn test_memory_block_sits_before_timestamp() {
        let prompt = SystemPromptBuilder::new()
            .memory(Some(
                "<memory>\n- [项目] 部署到 eu-central-1\n</memory>".to_string(),
            ))
            .build();
        let memory_pos = prompt.find("<memory>").expect("memory block present");
        let ts_pos = prompt.find("会话创建时间：").expect("timestamp present");
        assert!(
            memory_pos < ts_pos,
            "memory must stay inside the cached prefix"
        );
        assert!(prompt.contains("部署到 eu-central-1"));
    }

    #[test]
    fn test_memory_index_sits_before_timestamp() {
        let prompt = SystemPromptBuilder::new()
            .memory(Some("<memory>\n- pinned\n</memory>".to_string()))
            .memory_index(Some(
                "<memory-index>\n- [项目] note（note.key）：未固定\n</memory-index>".to_string(),
            ))
            .build();
        let pinned = prompt.find("<memory>").expect("pinned block");
        let index = prompt.find("<memory-index>").expect("index block");
        let ts = prompt.find("会话创建时间：").expect("timestamp");
        assert!(pinned < index && index < ts);
    }

    #[test]
    fn test_memory_block_absent_when_none() {
        let prompt = SystemPromptBuilder::new().memory(None).build();
        assert!(!prompt.contains("<memory>"));
    }

    #[test]
    fn test_project_context() {
        let files = vec![ContextFile {
            path: "/home/user/project/AGENTS.md".into(),
            content: "# Project rules\n- be tidy".to_string(),
        }];

        let prompt = SystemPromptBuilder::new().context_files(files).build();

        assert!(prompt.contains("<project_context>"));
        assert!(prompt.contains("<project_instructions path=\"/home/user/project/AGENTS.md\">"));
        assert!(prompt.contains("# Project rules\n- be tidy"));
        assert!(prompt.contains("</project_instructions>"));
        assert!(prompt.contains("</project_context>"));
    }

    #[test]
    fn test_multiple_context_files() {
        let files = vec![
            ContextFile {
                path: "/home/user/.rab/agent/AGENTS.md".into(),
                content: "# Global".to_string(),
            },
            ContextFile {
                path: "/home/user/project/AGENTS.md".into(),
                content: "# Project".to_string(),
            },
        ];

        let prompt = SystemPromptBuilder::new().context_files(files).build();

        // Both should appear
        assert!(prompt.contains("# Global"));
        assert!(prompt.contains("# Project"));
    }

    #[test]
    fn test_skills_section_empty() {
        let prompt = SystemPromptBuilder::new().skills(SkillSet::empty()).build();
        assert!(!prompt.contains("<available_skills>"));
    }

    #[test]
    fn test_date_and_cwd_at_end() {
        let prompt = SystemPromptBuilder::new()
            .cwd(Path::new("/home/user/project"))
            .build();

        let lines: Vec<&str> = prompt.lines().collect();
        // Last two lines should be date and cwd
        assert!(lines[lines.len() - 2].starts_with("会话创建时间："));
        assert_eq!(lines[lines.len() - 1], "当前工作目录：/home/user/project");
    }

    #[test]
    fn test_no_tools_shows_none() {
        let prompt = SystemPromptBuilder::new().build();
        assert!(prompt.contains("可用工具：\n（无）"));
    }

    #[test]
    fn test_bash_without_grep_find_ls() {
        let prompt = SystemPromptBuilder::new()
            .tool_snippets(vec![make_snippet("bash", "Execute bash")])
            .build();

        assert!(prompt.contains("使用 zsh（经由 bash 工具）执行文件操作"));
    }

    #[test]
    fn test_bash_with_grep() {
        let prompt = SystemPromptBuilder::new()
            .tool_snippets(vec![
                make_snippet("bash", "Execute bash"),
                make_snippet("grep", "Search text"),
            ])
            .build();

        // Should NOT add the bash-for-files guideline since grep is available
        assert!(!prompt.contains("使用 zsh（经由 bash 工具）"));
    }

    #[test]
    fn test_custom_prompt_still_gets_context_and_skills() {
        let files = vec![ContextFile {
            path: "/project/AGENTS.md".into(),
            content: "# Rules".to_string(),
        }];

        let prompt = SystemPromptBuilder::new()
            .custom_prompt(Some("Custom base.".to_string()))
            .context_files(files)
            .skills(SkillSet::empty())
            .build();

        assert!(prompt.starts_with("Custom base."));
        assert!(prompt.contains("<project_instructions"));
        assert!(prompt.contains("会话创建时间："));
    }

    #[test]
    fn test_full_build_integration() {
        let files = vec![ContextFile {
            path: "/home/user/project/AGENTS.md".into(),
            content: "# Project rules".to_string(),
        }];

        let prompt = SystemPromptBuilder::new()
            .tool_snippets(vec![
                make_snippet("read", "Read file contents"),
                make_snippet("edit", "Make precise edits"),
                make_snippet("bash", "Execute bash commands"),
                make_snippet("write", "Create or overwrite files"),
            ])
            .guidelines(vec![
                "Use the edit tool for precise changes with exact text matching".to_string(),
            ])
            .context_files(files)
            .skills(SkillSet::empty())
            .cwd(Path::new("/home/user/project"))
            .build();

        // Verify structure
        assert!(prompt.starts_with("你是 coder"));
        assert!(prompt.contains("可用工具："));
        assert!(prompt.contains("- read: Read file contents"));
        assert!(prompt.contains("工作准则："));
        assert!(prompt.contains("Make precise edits"));
        assert!(prompt.contains("<project_context>"));
        assert!(prompt.contains("# Project rules"));
        assert!(prompt.ends_with("/home/user/project"));

        // Verify order: guidelines before context before skills before date
        let guidelines_pos = prompt.find("工作准则：").unwrap();
        let context_pos = prompt.find("<project_context>").unwrap();
        let date_pos = prompt.find("会话创建时间：").unwrap();

        assert!(context_pos > guidelines_pos);
        assert!(date_pos > context_pos);
    }
}
