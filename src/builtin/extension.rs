//! Unified built-in extension providing all built-in tools and slash commands.
//!
//! Consolidates the former ReadExtension, WriteExtension, BashExtension,
//! EditExtension, and CommandsExtension into a single Extension implementation.

use crate::builtin::bash::{BashToolOptions, make_bash_tool};
use crate::builtin::commands::make_commands;
use crate::builtin::edit::{EditOperations, make_edit_tool};
use crate::builtin::memory_cmd::MemoryCommand;
use crate::builtin::memory_read::make_memory_tool;
use crate::builtin::read::{ReadOperations, make_read_tool};
use crate::builtin::remember::make_remember_tool;
use crate::builtin::session_search::{HistoryCommand, make_session_search_tool};
use crate::builtin::write::{WriteOperations, make_write_tool};
use crate::extension::{Extension, SlashCommand, ToolDefinition};

use std::borrow::Cow;
use std::path::PathBuf;
use std::sync::{Arc, Mutex};

/// Options for constructing a BuiltinExtension.
pub struct BuiltinOptions {
    pub cwd: PathBuf,
    pub read_operations: Arc<dyn ReadOperations>,
    pub write_operations: Arc<dyn WriteOperations>,
    pub edit_operations: Arc<dyn EditOperations>,
    pub bash_options: BashToolOptions,
    /// 当前模型是否支持图片输入（read 工具据此决定是否发送图片内容）。
    pub supports_images: bool,
}

impl Default for BuiltinOptions {
    fn default() -> Self {
        Self {
            cwd: PathBuf::from("."),
            read_operations: Arc::new(crate::builtin::read::DefaultReadOperations),
            write_operations: Arc::new(crate::builtin::write::DefaultWriteOperations),
            edit_operations: Arc::new(crate::builtin::edit::DefaultEditOperations),
            bash_options: BashToolOptions::default(),
            supports_images: true,
        }
    }
}

/// Single extension that provides all built-in tools and slash commands.
pub struct BuiltinExtension {
    /// 启动工作区：read/write/edit/bash 等文件工具使用。
    cwd: PathBuf,
    /// 项目作用域 cwd：记忆工具、命令与 recall 以会话 cwd 为准（`--session`
    /// 跨项目时与启动工作区不同）。默认与 `cwd` 相同。
    memory_cwd: PathBuf,
    /// Agent 配置目录（~/.rab/agent），记忆工具与命令使用。
    agent_dir: PathBuf,
    /// 当前项目实际使用的会话目录（含 --session-dir 覆盖）。
    session_dir: PathBuf,
    /// 模型自主记忆策略：ask / auto / off。
    memory_proactive: String,
    /// 记忆过期判定天数（0 关闭）。
    memory_stale_after_days: u64,
    /// 当前模型是否支持图片输入。
    supports_images: bool,
    read_operations: Arc<dyn ReadOperations>,
    write_operations: Arc<dyn WriteOperations>,
    edit_operations: Arc<dyn EditOperations>,
    bash_options: BashToolOptions,
    available_models: Mutex<Vec<String>>,
    provider_models: Mutex<Vec<(String, String)>>,
}

impl BuiltinExtension {
    pub fn new(cwd: PathBuf) -> Self {
        Self::with_options(BuiltinOptions {
            cwd,
            ..BuiltinOptions::default()
        })
    }

    pub fn with_options(options: BuiltinOptions) -> Self {
        let session_dir = crate::agent::session::get_default_session_dir(&options.cwd);
        Self {
            memory_cwd: options.cwd.clone(),
            cwd: options.cwd,
            agent_dir: crate::cli::args::get_agent_dir(),
            session_dir,
            memory_proactive: "ask".to_string(),
            memory_stale_after_days: crate::memory::DEFAULT_STALE_AFTER_DAYS,
            supports_images: options.supports_images,
            read_operations: options.read_operations,
            write_operations: options.write_operations,
            edit_operations: options.edit_operations,
            bash_options: options.bash_options,
            available_models: Mutex::new(Vec::new()),
            provider_models: Mutex::new(Vec::new()),
        }
    }

    /// 设置模型自主记忆策略（ask / auto / off）。
    pub fn with_memory_proactive(mut self, proactive: impl Into<String>) -> Self {
        self.memory_proactive = proactive.into();
        self
    }

    /// 设置记忆过期判定天数（0 关闭）。
    pub fn with_memory_stale_days(mut self, days: u64) -> Self {
        self.memory_stale_after_days = days;
        self
    }

    /// 设置实际使用的会话目录（--session-dir 覆盖）。
    pub fn with_session_dir(mut self, dir: impl Into<PathBuf>) -> Self {
        self.session_dir = dir.into();
        self
    }

    /// 设置当前模型是否支持图片输入。
    pub fn with_image_support(mut self, supports_images: bool) -> Self {
        self.supports_images = supports_images;
        self
    }

    /// Set custom read operations (e.g. for SSH targets).
    pub fn with_read_operations(mut self, ops: Arc<dyn ReadOperations>) -> Self {
        self.read_operations = ops;
        self
    }

    /// Set custom write operations (e.g. for SSH targets).
    pub fn with_write_operations(mut self, ops: Arc<dyn WriteOperations>) -> Self {
        self.write_operations = ops;
        self
    }

    /// Set custom edit operations (e.g. for SSH targets).
    pub fn with_edit_operations(mut self, ops: Arc<dyn EditOperations>) -> Self {
        self.edit_operations = ops;
        self
    }

    /// Set bash tool options.
    pub fn with_bash_options(mut self, options: BashToolOptions) -> Self {
        self.bash_options = options;
        self
    }

    /// Set available models (builder style).
    pub fn with_available_models(self, models: Vec<String>) -> Self {
        if let Ok(mut guard) = self.available_models.lock() {
            *guard = models;
        }
        self
    }

    /// Set provider models (builder style).
    pub fn with_provider_models(self, models: Vec<(String, String)>) -> Self {
        if let Ok(mut guard) = self.provider_models.lock() {
            *guard = models;
        }
        self
    }

    /// Update the set of available models (called on /reload after registry refresh).
    pub fn set_available_models(&self, models: Vec<String>) {
        if let Ok(mut guard) = self.available_models.lock() {
            *guard = models;
        }
    }

    /// Update the provider/model pairs (called on /reload after registry refresh).
    pub fn set_provider_models(&self, models: Vec<(String, String)>) {
        if let Ok(mut guard) = self.provider_models.lock() {
            *guard = models;
        }
    }
}

impl Extension for BuiltinExtension {
    fn name(&self) -> Cow<'static, str> {
        "builtin".into()
    }

    fn as_any(&self) -> &dyn std::any::Any {
        self
    }

    fn default_state(&self) -> crate::extension::ExtensionDefault {
        crate::extension::ExtensionDefault::Builtin
    }

    fn set_image_support(&mut self, supports_images: bool) {
        self.supports_images = supports_images;
    }

    fn set_session_dir(&mut self, session_dir: &std::path::Path) {
        self.session_dir = session_dir.to_path_buf();
    }

    fn set_cwd(&mut self, cwd: &std::path::Path) {
        self.memory_cwd = cwd.to_path_buf();
    }

    fn tools(&self) -> Vec<ToolDefinition> {
        let mut tools = vec![
            make_read_tool(
                self.cwd.clone(),
                self.read_operations.clone(),
                self.supports_images,
            ),
            make_write_tool(self.cwd.clone(), self.write_operations.clone()),
            make_edit_tool(self.cwd.clone(), self.edit_operations.clone()),
            make_bash_tool(
                self.cwd.clone(),
                self.bash_options.shell_path.clone(),
                self.bash_options.command_prefix.clone(),
                self.bash_options.operations.clone(),
            ),
            make_session_search_tool(self.session_dir.clone()),
            make_memory_tool(self.memory_cwd.clone(), self.agent_dir.clone()),
            crate::builtin::tasks::make_task_output_tool(),
            crate::builtin::tasks::make_task_kill_tool(),
        ];
        if let Some(remember) = make_remember_tool(
            self.memory_cwd.clone(),
            self.agent_dir.clone(),
            self.memory_proactive.clone(),
        ) {
            tools.push(remember);
        }
        tools
    }

    fn commands(&self) -> Vec<SlashCommand> {
        let mut commands = make_commands(&self.available_models, &self.provider_models, &self.cwd);
        commands.push(SlashCommand {
            name: "memory".to_string(),
            description: "管理长期记忆（列出/添加/固定/删除）".to_string(),
            handler: Box::new(MemoryCommand::new(
                self.memory_cwd.clone(),
                self.agent_dir.clone(),
                self.memory_stale_after_days,
            )),
        });
        commands.push(SlashCommand {
            name: "history".to_string(),
            description: "检索历史会话（/history <关键词> [--all] [--limit N]）".to_string(),
            handler: Box::new(HistoryCommand::new(self.session_dir.clone())),
        });
        commands
    }
}

#[cfg(test)]
mod tests {
    use super::BuiltinExtension;
    use crate::extension::Extension;

    /// 会话切换只改变项目作用域（记忆），文件工具保持启动工作区。
    #[test]
    fn set_cwd_updates_memory_scope_only() {
        let workspace = tempfile::tempdir().unwrap();
        let project = tempfile::tempdir().unwrap();
        let mut ext = BuiltinExtension::new(workspace.path().to_path_buf());

        ext.set_cwd(project.path());

        assert_eq!(ext.memory_cwd, project.path());
        assert_eq!(ext.cwd, workspace.path());
    }
}
