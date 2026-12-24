use std::sync::{Arc, Mutex};

use serde_json::json;

use super::*;
use crate::command::{CommandBus, CommandId, ExecuteOptions, builtin_ids};

fn test_session() -> Session {
    Session::new(Project::new("撤销测试").expect("工程")).expect("会话")
}

fn id(text: &str) -> CommandId {
    CommandId::new(text).expect("命令 ID")
}

fn view(center_x: f64, scale: f64) -> ViewState {
    ViewState {
        center_x,
        center_y: 0.0,
        scale,
        rotation: 0.0,
        viewport_width: 800.0,
        viewport_height: 600.0,
    }
}

#[test]
fn history_limits_defaults_and_validation() {
    let stack = UndoStack::new();
    assert_eq!(
        stack.limits(),
        HistoryLimits {
            max_entries: DEFAULT_MAX_ENTRIES,
            max_bytes: DEFAULT_MAX_BYTES
        }
    );
    assert_eq!(DEFAULT_MAX_ENTRIES, 100);
    assert_eq!(DEFAULT_MAX_BYTES, 16 * 1024 * 1024);
    assert!(!stack.can_undo());
    assert!(!stack.can_redo());
    assert_eq!(stack.undo_depth(), 0);
    assert_eq!(stack.redo_depth(), 0);
    assert_eq!(stack.history_bytes(), 0);
    assert_eq!(stack.redo_bytes(), 0);
    assert_eq!(stack.evicted_count(), 0);
    assert!(!stack.is_in_transaction());
    assert_eq!(stack.open_depth(), 0);
    assert!(stack.undo_label().is_none());
    assert!(stack.redo_label().is_none());
    assert!(stack.undo_entries().is_empty());
    assert!(stack.redo_entries().is_empty());

    let err = UndoStack::with_limits(HistoryLimits::new(0, 100)).expect_err("0 条");
    assert!(err.to_string().contains("max_entries"), "{err}");
    let err = UndoStack::with_limits(HistoryLimits::new(10, 0)).expect_err("0 字节");
    assert!(err.to_string().contains("max_bytes"), "{err}");

    let mut stack = UndoStack::with_limits(HistoryLimits::new(5, 1024)).expect("自定义上限");
    assert_eq!(stack.limits().max_entries, 5);
    assert_eq!(stack.limits().max_bytes, 1024);
    let err = stack
        .set_limits(HistoryLimits::new(0, 1024))
        .expect_err("非法上限");
    assert!(err.to_string().contains("max_entries"), "{err}");
    assert_eq!(stack.limits().max_entries, 5, "非法上限不应生效");
    let err = stack
        .set_limits(HistoryLimits::new(5, 0))
        .expect_err("非法字节上限");
    assert!(err.to_string().contains("max_bytes"), "{err}");
    assert_eq!(stack.limits().max_bytes, 1024);
}

#[test]
fn single_undo_and_redo_restore_exact_snapshot() {
    let mut session = test_session();
    session.add_layer("底图").expect("底图");
    let mut history = UndoStack::new();
    let before = session.snapshot();

    history.begin(&session, "添加图层").expect("开始");
    assert!(history.is_in_transaction());
    assert_eq!(history.open_depth(), 1);
    session.add_layer("道路").expect("道路");
    session.set_visibility(1, false).expect("隐藏");
    let committed = history
        .commit(&mut session)
        .expect("提交")
        .expect("应有记录");
    assert_eq!(committed.action, HistoryAction::Commit);
    assert_eq!(committed.action.as_str(), "commit");
    assert_eq!(committed.label, "添加图层");
    assert!(!committed.merged);
    assert_eq!(committed.events.len(), 2);
    let after = session.snapshot();
    assert_ne!(before, after);
    assert_eq!(history.undo_depth(), 1);
    assert_eq!(history.undo_label(), Some("添加图层"));
    assert!(history.can_undo());
    assert!(!history.can_redo());
    assert!(history.history_bytes() > 0);
    assert!(history.undo_entries()[0].bytes > 0);
    assert_eq!(history.undo_entries()[0].event_count, 2);

    let undone = history.undo(&mut session).expect("撤销").expect("应撤销");
    assert_eq!(undone.action, HistoryAction::Undo);
    assert_eq!(undone.label, "添加图层");
    assert_eq!(undone.events.len(), 2);
    assert_eq!(session.snapshot(), before, "撤销后快照应与事务前一致");
    assert_eq!(history.undo_depth(), 0);
    assert_eq!(history.redo_depth(), 1);
    assert_eq!(history.history_bytes(), 0);
    assert!(history.redo_bytes() > 0);
    assert_eq!(history.redo_label(), Some("添加图层"));
    assert_eq!(history.redo_entries()[0].label, "添加图层");
    assert!(history.undo(&mut session).expect("再次撤销").is_none());

    let redone = history.redo(&mut session).expect("重做").expect("应重做");
    assert_eq!(redone.action, HistoryAction::Redo);
    assert_eq!(redone.events.len(), 2);
    assert_eq!(session.snapshot(), after, "重做后快照应与撤销前一致");
    assert_eq!(history.undo_depth(), 1);
    assert_eq!(history.redo_depth(), 0);
    assert_eq!(history.redo_bytes(), 0);
    assert!(history.redo(&mut session).expect("再次重做").is_none());
}

#[test]
fn multiple_transactions_undo_and_redo_in_lifo_order() {
    let mut session = test_session();
    let mut history = UndoStack::new();
    let initial = session.snapshot();
    let mut snapshots = vec![initial.clone()];
    for name in ["A", "B", "C"] {
        history
            .begin(&session, format!("添加 {name}"))
            .expect("开始");
        session.add_layer(name).expect("添加");
        history.commit(&mut session).expect("提交").expect("记录");
        snapshots.push(session.snapshot());
    }
    assert_eq!(history.undo_depth(), 3);
    assert_eq!(history.undo_label(), Some("添加 C"));
    let labels: Vec<String> = history
        .undo_entries()
        .into_iter()
        .map(|summary| summary.label)
        .collect();
    assert_eq!(labels, vec!["添加 A", "添加 B", "添加 C"]);

    for (index, expected) in snapshots.iter().rev().skip(1).enumerate() {
        let outcome = history.undo(&mut session).expect("撤销").expect("应撤销");
        assert!(outcome.label.starts_with("添加"), "{}", outcome.label);
        assert_eq!(
            &session.snapshot(),
            expected,
            "第 {} 次撤销快照不符",
            index + 1
        );
    }
    assert!(!history.can_undo());
    assert_eq!(history.redo_depth(), 3);
    assert_eq!(session.snapshot(), initial);

    for (index, expected) in snapshots.iter().skip(1).enumerate() {
        let outcome = history.redo(&mut session).expect("重做").expect("应重做");
        assert_eq!(outcome.action, HistoryAction::Redo);
        assert_eq!(
            &session.snapshot(),
            expected,
            "第 {} 次重做快照不符",
            index + 1
        );
    }
    assert_eq!(history.undo_depth(), 3);
    assert!(!history.can_redo());
}

#[test]
fn redo_is_cleared_by_new_commit() {
    let mut session = test_session();
    let mut history = UndoStack::new();
    for name in ["A", "B"] {
        history.begin(&session, "添加").expect("开始");
        session.add_layer(name).expect("添加");
        history.commit(&mut session).expect("提交").expect("记录");
    }
    history.undo(&mut session).expect("撤销").expect("撤销");
    history.undo(&mut session).expect("撤销").expect("撤销");
    assert_eq!(history.redo_depth(), 2);
    let state_after_undo = session.snapshot();

    history.begin(&session, "添加 C").expect("开始");
    session.add_layer("C").expect("添加");
    let committed = history.commit(&mut session).expect("提交").expect("记录");
    assert_eq!(committed.label, "添加 C");
    assert_eq!(history.redo_depth(), 0, "新提交应清空 Redo");
    assert!(history.redo(&mut session).expect("重做").is_none());
    assert_eq!(history.undo_depth(), 1);
    assert_eq!(session.layers().len(), 1);

    history.undo(&mut session).expect("撤销").expect("撤销");
    assert_eq!(session.snapshot(), state_after_undo);
    assert!(session.layers().is_empty());
    assert!(!history.can_undo());
}

#[test]
fn nested_transactions_commit_and_rollback() {
    let mut session = test_session();
    let mut history = UndoStack::new();
    let initial = session.snapshot();

    history.begin(&session, "外层").expect("外层");
    session.add_layer("外层图层").expect("外层图层");
    assert_eq!(history.open_depth(), 1);

    history.begin(&session, "内层").expect("内层");
    assert_eq!(history.open_depth(), 2);
    session.add_layer("内层图层").expect("内层图层");
    session.set_visibility(1, false).expect("隐藏");
    let rolled = history.rollback(&mut session).expect("内层回滚");
    assert_eq!(rolled.action, HistoryAction::Rollback);
    assert_eq!(rolled.label, "内层");
    assert_eq!(
        rolled.events.len(),
        2,
        "回滚发出逆事件（VisibilityChanged + LayerRemoved）"
    );
    assert_eq!(history.open_depth(), 1, "外层事务仍打开");
    assert_eq!(history.undo_depth(), 0);
    assert_eq!(session.layers().len(), 1);
    assert_eq!(session.layers()[0].name, "外层图层");
    assert!(session.layers()[0].visible, "内层可见性修改已撤回");

    // 内层回滚后外层继续操作并提交
    session.add_layer("外层图层2").expect("外层图层2");
    let committed = history
        .commit(&mut session)
        .expect("外层提交")
        .expect("记录");
    assert_eq!(committed.label, "外层");
    assert_eq!(
        committed.events.len(),
        2,
        "只包含外层的两个 LayerAdded，不含内层已回滚事件"
    );
    assert!(!history.is_in_transaction());
    assert_eq!(history.undo_depth(), 1);
    let after = session.snapshot();

    let undone = history.undo(&mut session).expect("撤销").expect("应撤销");
    assert_eq!(undone.events.len(), 2);
    assert_eq!(session.snapshot(), initial, "撤销外层后应回到最初状态");
    assert!(session.layers().is_empty());

    let redone = history.redo(&mut session).expect("重做").expect("应重做");
    assert_eq!(redone.events.len(), 2);
    assert_eq!(session.snapshot(), after, "重做不应恢复内层已回滚的修改");
    let names: Vec<&str> = session.layers().iter().map(|l| l.name.as_str()).collect();
    assert_eq!(names, vec!["外层图层", "外层图层2"]);
}

#[test]
fn nested_commit_folds_into_outer_single_entry() {
    let mut session = test_session();
    let mut history = UndoStack::new();
    let initial = session.snapshot();
    history.begin(&session, "外层").expect("外层");
    session.add_layer("A").expect("A");
    history.begin(&session, "内层").expect("内层");
    session.add_layer("B").expect("B");
    let nested = history.commit(&mut session).expect("内层提交");
    assert!(nested.is_none(), "内层提交不产生历史记录");
    assert_eq!(history.undo_depth(), 0);
    assert_eq!(history.open_depth(), 1);

    let outer = history
        .commit(&mut session)
        .expect("外层提交")
        .expect("外层记录");
    assert_eq!(outer.label, "外层");
    assert_eq!(outer.events.len(), 2, "外层历史应包含内层事件");
    assert_eq!(history.undo_depth(), 1);
    let after = session.snapshot();

    history.undo(&mut session).expect("撤销").expect("撤销");
    assert_eq!(session.snapshot(), initial, "一次撤销应同时撤销外层与内层");
    history.redo(&mut session).expect("重做").expect("重做");
    assert_eq!(session.snapshot(), after);
}

#[test]
fn outer_rollback_discards_committed_inner() {
    let mut session = test_session();
    let mut history = UndoStack::new();
    let initial = session.snapshot();
    history.begin(&session, "外层").expect("外层");
    session.add_layer("A").expect("A");
    history.begin(&session, "内层").expect("内层");
    session.add_layer("B").expect("B");
    assert!(history.commit(&mut session).expect("内层提交").is_none());
    let rolled = history.rollback(&mut session).expect("外层回滚");
    assert_eq!(rolled.label, "外层");
    assert_eq!(rolled.events.len(), 2);
    assert_eq!(session.snapshot(), initial);
    assert!(!history.is_in_transaction());
    assert_eq!(history.undo_depth(), 0);
    assert!(!history.can_redo());
}

#[test]
fn commit_and_rollback_edge_cases() {
    let mut session = test_session();
    let mut history = UndoStack::new();
    let err = history.commit(&mut session).expect_err("无事务提交");
    assert!(err.to_string().contains("没有进行中的事务"), "{err}");
    let err = history.rollback(&mut session).expect_err("无事务回滚");
    assert!(err.to_string().contains("没有进行中的事务"), "{err}");

    // 空事务：不产生历史记录
    let before = session.snapshot();
    history.begin(&session, "空操作").expect("开始");
    assert!(history.commit(&mut session).expect("提交").is_none());
    assert_eq!(history.undo_depth(), 0);
    assert!(!history.is_in_transaction());

    history.begin(&session, "空回滚").expect("开始");
    let rolled = history.rollback(&mut session).expect("回滚");
    assert!(rolled.events.is_empty());
    assert_eq!(session.snapshot(), before);
    assert!(!history.is_in_transaction());

    // 空标签回退为默认名
    history.begin(&session, "  ").expect("开始");
    session.add_layer("A").expect("A");
    let committed = history.commit(&mut session).expect("提交").expect("记录");
    assert_eq!(committed.label, "未命名操作");

    // 空合并键被拒绝，且不开启事务
    let err = history
        .begin_mergeable(&session, "拖动", "  ")
        .expect_err("空合并键");
    assert!(err.to_string().contains("merge_key"), "{err}");
    assert!(!history.is_in_transaction());
}

#[test]
fn inverse_covers_all_event_kinds_and_round_trips() {
    let mut session = test_session();
    session.add_layer("道路").expect("道路");
    session.add_layer("河流").expect("河流");
    session.add_layer("建筑").expect("建筑");
    session.select_features(1, vec![2, 1]).expect("选择");
    let mut history = UndoStack::new();
    let initial = session.snapshot();

    // 1. LayerAdded
    history.begin(&session, "添加图层").expect("开始");
    session.add_layer("植被").expect("植被");
    history.commit(&mut session).expect("提交").expect("记录");
    // 2. LayerRemoved（同时清理选择）
    history.begin(&session, "删除图层").expect("开始");
    session.select_features(2, vec![9]).expect("选择");
    session.remove_layer(2).expect("删除");
    history.commit(&mut session).expect("提交").expect("记录");
    // 3. LayerReordered
    history.begin(&session, "重排图层").expect("开始");
    session.reorder_layer(3, 0).expect("重排");
    history.commit(&mut session).expect("提交").expect("记录");
    // 4. VisibilityChanged
    history.begin(&session, "隐藏图层").expect("开始");
    session.set_visibility(1, false).expect("隐藏");
    history.commit(&mut session).expect("提交").expect("记录");
    // 5. SelectionChanged
    history.begin(&session, "选择要素").expect("开始");
    session.select_features(1, vec![7, 3]).expect("选择");
    history.commit(&mut session).expect("提交").expect("记录");
    // 6. ViewChanged
    history.begin(&session, "平移视图").expect("开始");
    session.set_view(view(100.0, 2.0)).expect("视图");
    history.commit(&mut session).expect("提交").expect("记录");
    // 7. ProjectLoaded
    history.begin(&session, "载入工程").expect("开始");
    session
        .load_project(
            Project::new("新工程").expect("工程").with_crs("EPSG:4490"),
            vec![LayerEntry::new(1, "唯一图层").expect("图层")],
            view(5.0, 0.5),
        )
        .expect("载入");
    history.commit(&mut session).expect("提交").expect("记录");

    assert_eq!(history.undo_depth(), 7);
    let final_snapshot = session.snapshot();
    let mut labels = Vec::new();
    for _ in 0..7 {
        let outcome = history.undo(&mut session).expect("撤销").expect("应撤销");
        assert!(
            !outcome.events.is_empty(),
            "撤销 {} 应产生事件",
            outcome.label
        );
        labels.push(outcome.label);
    }
    assert_eq!(
        labels,
        vec![
            "载入工程",
            "平移视图",
            "选择要素",
            "隐藏图层",
            "重排图层",
            "删除图层",
            "添加图层"
        ]
    );
    assert_eq!(session.snapshot(), initial, "全部撤销后应回到初始快照");
    assert!(!history.can_undo());

    for _ in 0..7 {
        let outcome = history.redo(&mut session).expect("重做").expect("应重做");
        assert!(!outcome.events.is_empty());
    }
    assert_eq!(
        session.snapshot(),
        final_snapshot,
        "全部重做后应与最终快照一致"
    );
    assert_eq!(session.project().name, "新工程");
    assert_eq!(session.layers().len(), 1);
    assert_eq!(session.layers()[0].name, "唯一图层");
    assert!(!history.can_redo());
}

#[test]
fn undo_restores_next_layer_id_exactly_after_project_loaded() {
    let mut session = test_session();
    session.add_layer("A").expect("A");
    session.add_layer("B").expect("B");
    session.remove_layer(2).expect("删除 B");
    assert_eq!(session.next_layer_id(), 3);
    assert_eq!(session.layers().len(), 1);
    let mut history = UndoStack::new();
    let before = session.snapshot();

    history.begin(&session, "载入工程").expect("开始");
    session
        .load_project(
            Project::new("另一工程").expect("工程"),
            vec![LayerEntry::new(7, "X").expect("图层")],
            ViewState::default(),
        )
        .expect("载入");
    history.commit(&mut session).expect("提交").expect("记录");
    assert_eq!(session.next_layer_id(), 8);

    let undone = history.undo(&mut session).expect("撤销").expect("应撤销");
    assert_eq!(undone.action, HistoryAction::Undo);
    assert_eq!(session.snapshot(), before, "next_layer_id 也应精确恢复为 3");
    assert_eq!(session.next_layer_id(), 3);
    assert_eq!(session.project().name, "撤销测试");

    history.redo(&mut session).expect("重做").expect("应重做");
    assert_eq!(session.next_layer_id(), 8);
    assert_eq!(session.layers().len(), 1);
    assert_eq!(session.layers()[0].id, 7);
}

#[test]
fn merge_consecutive_same_key_transactions() {
    let mut session = test_session();
    session.set_view(view(0.0, 1.0)).expect("视图");
    let mut history = UndoStack::new();
    let initial = session.snapshot();

    history
        .begin_mergeable(&session, "平移视图", "view.drag")
        .expect("开始");
    session.set_view(view(10.0, 1.0)).expect("视图");
    let first = history.commit(&mut session).expect("提交").expect("记录");
    assert!(!first.merged);
    assert_eq!(history.undo_depth(), 1);

    history
        .begin_mergeable(&session, "平移视图", "view.drag")
        .expect("开始");
    session.set_view(view(20.0, 1.0)).expect("视图");
    let second = history.commit(&mut session).expect("提交").expect("记录");
    assert!(second.merged, "相同合并键应合并");
    assert_eq!(second.events.len(), 1);
    assert_eq!(history.undo_depth(), 1, "连续同类操作合并为一条历史");
    assert_eq!(history.undo_label(), Some("平移视图"));
    let summary = &history.undo_entries()[0];
    assert_eq!(summary.event_count, 2);
    assert_eq!(summary.merge_key.as_deref(), Some("view.drag"));
    let final_snapshot = session.snapshot();

    let undone = history.undo(&mut session).expect("撤销").expect("应撤销");
    assert_eq!(undone.events.len(), 2, "合并后的撤销一次回退两步");
    assert_eq!(session.view(), view(0.0, 1.0));
    assert_eq!(session.snapshot(), initial);

    history.redo(&mut session).expect("重做").expect("应重做");
    assert_eq!(session.snapshot(), final_snapshot);
    assert_eq!(session.view().center_x, 20.0);
}

#[test]
fn merge_requires_same_key_and_empty_redo() {
    let mut session = test_session();
    session.set_view(view(0.0, 1.0)).expect("视图");
    let mut history = UndoStack::new();

    // 不同合并键不合并
    history
        .begin_mergeable(&session, "平移视图", "view.pan")
        .expect("开始");
    session.set_view(view(1.0, 1.0)).expect("视图");
    assert!(
        !history
            .commit(&mut session)
            .expect("提交")
            .expect("记录")
            .merged
    );
    history
        .begin_mergeable(&session, "缩放视图", "view.zoom")
        .expect("开始");
    session.set_view(view(1.0, 2.0)).expect("视图");
    assert!(
        !history
            .commit(&mut session)
            .expect("提交")
            .expect("记录")
            .merged
    );
    assert_eq!(history.undo_depth(), 2);

    // 无合并键（普通事务）不合并
    history.begin(&session, "平移视图").expect("开始");
    session.set_view(view(2.0, 2.0)).expect("视图");
    assert!(
        !history
            .commit(&mut session)
            .expect("提交")
            .expect("记录")
            .merged
    );
    history.begin(&session, "平移视图").expect("开始");
    session.set_view(view(3.0, 2.0)).expect("视图");
    assert!(
        !history
            .commit(&mut session)
            .expect("提交")
            .expect("记录")
            .merged
    );
    assert_eq!(history.undo_depth(), 4);

    // 撤销后（Redo 非空）即使键相同也不合并，避免跨分支
    history.clear();
    session.set_view(view(0.0, 1.0)).expect("视图");
    history
        .begin_mergeable(&session, "平移", "view.pan")
        .expect("开始");
    session.set_view(view(1.0, 1.0)).expect("视图");
    history.commit(&mut session).expect("提交").expect("记录");
    history
        .begin_mergeable(&session, "缩放", "view.zoom")
        .expect("开始");
    session.set_view(view(1.0, 2.0)).expect("视图");
    history.commit(&mut session).expect("提交").expect("记录");
    history.undo(&mut session).expect("撤销").expect("撤销");
    assert_eq!(history.redo_depth(), 1);
    assert_eq!(history.undo_depth(), 1);
    assert_eq!(history.undo_label(), Some("平移"));

    history
        .begin_mergeable(&session, "平移", "view.pan")
        .expect("开始");
    session.set_view(view(2.0, 1.0)).expect("视图");
    let outcome = history.commit(&mut session).expect("提交").expect("记录");
    assert!(!outcome.merged, "Redo 非空时不应合并到上一条历史");
    assert_eq!(history.undo_depth(), 2, "新操作应作为独立历史记录");
    assert_eq!(history.redo_depth(), 0);
    history.undo(&mut session).expect("撤销").expect("撤销");
    assert_eq!(session.view(), view(1.0, 1.0), "只撤销新操作");
}

#[test]
fn evicts_oldest_when_over_entry_limit() {
    let mut session = test_session();
    let mut history =
        UndoStack::with_limits(HistoryLimits::new(2, DEFAULT_MAX_BYTES)).expect("上限");
    let mut snapshots = vec![session.snapshot()];
    for name in ["A", "B", "C"] {
        history
            .begin(&session, format!("添加 {name}"))
            .expect("开始");
        session.add_layer(name).expect("添加");
        history.commit(&mut session).expect("提交").expect("记录");
        snapshots.push(session.snapshot());
    }
    assert_eq!(history.undo_depth(), 2);
    assert_eq!(history.evicted_count(), 1);
    let labels: Vec<String> = history
        .undo_entries()
        .into_iter()
        .map(|summary| summary.label)
        .collect();
    assert_eq!(labels, vec!["添加 B", "添加 C"], "应淘汰最旧的「添加 A」");

    // 撤销两次只能回到「添加 A」之后的状态（A 的历史已丢失）
    history.undo(&mut session).expect("撤销").expect("撤销");
    assert_eq!(session.snapshot(), snapshots[2]);
    history.undo(&mut session).expect("撤销").expect("撤销");
    assert_eq!(session.snapshot(), snapshots[1]);
    assert!(!history.can_undo());
    assert_eq!(session.layers().len(), 1);
    assert_eq!(session.layers()[0].name, "A");
}

#[test]
fn byte_limit_evicts_oldest_and_keeps_newest() {
    let mut session = test_session();
    // 上限 1 字节：每条记录都超限，只保留最新一条
    let mut history = UndoStack::with_limits(HistoryLimits::new(100, 1)).expect("上限");
    for name in ["A", "B"] {
        history
            .begin(&session, format!("添加 {name}"))
            .expect("开始");
        session.add_layer(name).expect("添加");
        history.commit(&mut session).expect("提交").expect("记录");
    }
    assert_eq!(
        history.undo_depth(),
        1,
        "每次提交都超过字节上限，只保留最新一条"
    );
    assert_eq!(history.evicted_count(), 1);
    assert_eq!(history.undo_label(), Some("添加 B"));
    assert!(
        history.history_bytes() > history.limits().max_bytes,
        "单条超限时仍保留最新一条"
    );
    let after = session.snapshot();
    history
        .undo(&mut session)
        .expect("撤销")
        .expect("应可撤销最新一条");
    assert_eq!(session.layers().len(), 1);
    assert_eq!(session.layers()[0].name, "A");
    history.redo(&mut session).expect("重做").expect("应可重做");
    assert_eq!(session.snapshot(), after);

    // 用 set_limits 收紧到刚好容纳不下两条：淘汰最旧，保留最新
    let mut history = UndoStack::new();
    history.begin(&session, "添加 C").expect("开始");
    session.add_layer("C").expect("添加");
    history.commit(&mut session).expect("提交").expect("记录");
    history.begin(&session, "添加 D").expect("开始");
    session.add_layer("D").expect("添加");
    history.commit(&mut session).expect("提交").expect("记录");
    assert_eq!(history.undo_depth(), 2);
    let total = history.history_bytes();
    history
        .set_limits(HistoryLimits::new(100, total - 1))
        .expect("收紧");
    assert_eq!(history.undo_depth(), 1);
    assert_eq!(history.evicted_count(), 1);
    assert_eq!(history.undo_label(), Some("添加 D"));
}

#[test]
fn set_limits_truncates_history() {
    let mut session = test_session();
    let mut history = UndoStack::new();
    for name in ["A", "B", "C"] {
        history
            .begin(&session, format!("添加 {name}"))
            .expect("开始");
        session.add_layer(name).expect("添加");
        history.commit(&mut session).expect("提交").expect("记录");
    }
    assert_eq!(history.undo_depth(), 3);
    history
        .set_limits(HistoryLimits::new(1, DEFAULT_MAX_BYTES))
        .expect("上限");
    assert_eq!(history.undo_depth(), 1);
    assert_eq!(history.evicted_count(), 2);
    assert_eq!(history.undo_label(), Some("添加 C"));

    history.clear();
    assert!(!history.can_undo());
    assert!(!history.can_redo());
    assert_eq!(history.history_bytes(), 0);
    assert_eq!(history.redo_bytes(), 0);
}

#[test]
fn bus_execute_in_transaction_undo_redo_publish_events() {
    let bus = CommandBus::with_builtins().expect("总线");
    let mut session = test_session();
    let mut history = UndoStack::new();
    let events = Arc::new(Mutex::new(Vec::new()));
    let sink = Arc::clone(&events);
    bus.subscribe(Arc::new(move |event| {
        sink.lock().expect("锁").push(event.clone());
    }));

    // 命令在事务中执行：提交为一条历史
    let outcome = bus
        .execute_in_transaction(
            &mut session,
            &mut history,
            &id(builtin_ids::LAYER_ADD),
            json!({"name": "道路"}),
            &ExecuteOptions::new(),
        )
        .expect("添加");
    assert_eq!(outcome.events.len(), 1);
    assert_eq!(history.undo_depth(), 1);
    assert_eq!(history.undo_label(), Some("添加图层"));
    assert_eq!(events.lock().expect("锁").len(), 1);

    let outcome = bus
        .execute_in_transaction(
            &mut session,
            &mut history,
            &id(builtin_ids::LAYER_REMOVE),
            json!({"layer_id": 1}),
            &ExecuteOptions::new().with_confirm(true),
        )
        .expect("删除");
    assert_eq!(outcome.events.len(), 1);
    assert_eq!(history.undo_depth(), 2);
    assert_eq!(events.lock().expect("锁").len(), 2);
    assert!(session.layers().is_empty());

    // 撤销通过总线发布逆事件
    let undone = bus
        .undo(&mut session, &mut history)
        .expect("撤销")
        .expect("应撤销");
    assert_eq!(undone.action, HistoryAction::Undo);
    assert_eq!(undone.events.len(), 1);
    assert_eq!(session.layers().len(), 1);
    assert_eq!(
        events.lock().expect("锁").len(),
        3,
        "订阅者应收到撤销产生的逆事件"
    );
    assert!(matches!(
        events.lock().expect("锁")[2],
        EngineEvent::LayerAdded { .. }
    ));

    // 重做通过总线发布原事件
    let redone = bus
        .redo(&mut session, &mut history)
        .expect("重做")
        .expect("应重做");
    assert_eq!(redone.action, HistoryAction::Redo);
    assert_eq!(events.lock().expect("锁").len(), 4);
    assert!(matches!(
        events.lock().expect("锁")[3],
        EngineEvent::LayerRemoved { .. }
    ));
    assert!(session.layers().is_empty());

    // 失败的命令不留下历史、不发布事件、不残留事务
    let before = session.snapshot();
    let published = events.lock().expect("锁").len();
    let err = bus
        .execute_in_transaction(
            &mut session,
            &mut history,
            &id(builtin_ids::LAYER_ADD),
            json!({"name": ""}),
            &ExecuteOptions::new(),
        )
        .expect_err("参数错误");
    assert!(err.to_string().contains("params.name"), "{err}");
    assert!(!history.is_in_transaction());
    assert_eq!(history.undo_depth(), 2);
    assert_eq!(session.snapshot(), before);
    assert_eq!(events.lock().expect("锁").len(), published);

    // 需确认命令未确认同样不留下事务
    let err = bus
        .execute_in_transaction(
            &mut session,
            &mut history,
            &id(builtin_ids::LAYER_REMOVE),
            json!({"layer_id": 1}),
            &ExecuteOptions::new(),
        )
        .expect_err("未确认");
    assert!(err.to_string().contains("需要确认"), "{err}");
    assert!(!history.is_in_transaction());
    assert_eq!(history.undo_depth(), 2);
    assert_eq!(events.lock().expect("锁").len(), published);

    // 未知命令不开启事务
    let err = bus
        .execute_in_transaction(
            &mut session,
            &mut history,
            &id("no.such"),
            json!({}),
            &ExecuteOptions::new(),
        )
        .expect_err("未知命令");
    assert!(err.to_string().contains("未知命令"), "{err}");
    assert!(!history.is_in_transaction());

    // 无历史时撤销/重做返回 None
    let mut empty = UndoStack::new();
    assert!(bus.undo(&mut session, &mut empty).expect("撤销").is_none());
    assert!(bus.redo(&mut session, &mut empty).expect("重做").is_none());
}
