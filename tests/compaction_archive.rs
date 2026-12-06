//! 归档式压缩：不调用 LLM，写入可检索的指针。

use rab::agent::AgentSession;
use rab::agent::session::KIND_COMPACTION;
use yoagent::types::{AgentMessage, Message};

#[tokio::test]
async fn archive_compaction_writes_pointer_without_provider() {
    let project = tempfile::tempdir().unwrap();
    let sessions = tempfile::tempdir().unwrap();
    let mut session = AgentSession::create(project.path(), Some(sessions.path()));

    for index in 0..6 {
        session
            .session_mut()
            .append_message(AgentMessage::Llm(Message::user(format!(
                "第 {index} 条历史消息，内容用于触发压缩。"
            ))));
        session
            .session_mut()
            .append_message(AgentMessage::Llm(Message::assistant(
                vec![yoagent::types::Content::Text {
                    text: format!("第 {index} 条回复"),
                }],
                yoagent::types::StopReason::Stop,
                "deepseek-flash",
                "deepseek",
                yoagent::types::Usage::default(),
            )));
    }

    session.apply_compaction_config(&rab::settings::CompactionConfig {
        mode: Some("archive".to_string()),
        keep_recent_tokens: Some(1),
        ..Default::default()
    });

    // 归档模式不需要 API key；session_dir 已设置，因此可生成可检索指针。
    let summary = session
        .run_manual_compact(None)
        .await
        .expect("archive compaction should succeed");
    assert!(summary.contains("已完整归档"), "{summary}");
    assert!(summary.contains("read"), "{summary}");
    assert!(summary.contains("grep"), "{summary}");

    let compaction = session
        .session()
        .get_entries()
        .iter()
        .rev()
        .find_map(|entry| match &entry.message {
            AgentMessage::Extension(ext) if ext.kind == KIND_COMPACTION => Some(ext),
            _ => None,
        })
        .expect("compaction entry");
    assert!(
        compaction.data["summary"]
            .as_str()
            .unwrap()
            .contains("已完整归档")
    );
    assert_eq!(compaction.data["details"]["mode"], "archive");
    assert_eq!(
        compaction.data["details"]["sessionId"].as_str(),
        Some(session.session_id().as_str())
    );
    let archive_path = compaction.data["details"]["archivePath"]
        .as_str()
        .expect("archive path");
    let body = std::fs::read_to_string(archive_path).expect("archive file");
    assert!(body.contains("第 0 条历史消息"), "{body}");

    // 会话文件已落盘，session_search 才能找到归档记录。
    let files: Vec<_> = std::fs::read_dir(sessions.path())
        .unwrap()
        .flatten()
        .filter(|entry| entry.path().extension().is_some_and(|ext| ext == "jsonl"))
        .collect();
    assert!(!files.is_empty(), "session file should be flushed");
}
