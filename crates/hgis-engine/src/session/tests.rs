use std::collections::BTreeMap;

use super::*;

fn test_session() -> Session {
    Session::new(Project::new("测试工程").expect("工程")).expect("会话")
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
fn new_session_defaults_and_project_validation() {
    let session = test_session();
    assert_eq!(session.project().name, "测试工程");
    assert!(session.project().path.is_none());
    assert!(session.project().crs.is_none());
    assert!(session.layers().is_empty());
    assert!(session.selection().is_empty());
    assert_eq!(session.selection().feature_count(), 0);
    assert_eq!(session.view(), ViewState::default());
    assert_eq!(session.next_layer_id(), 1);
    assert!(session.events().is_empty());

    assert!(Project::new("").is_err());
    assert!(Project::new("   ").is_err());
    let project = Project::new("工程").expect("工程");
    assert!(
        Session::new(Project {
            name: " ".to_string(),
            path: None,
            crs: None,
        })
        .is_err()
    );
    let project = project.with_path("/tmp/a.hgisproj").with_crs("EPSG:4490");
    assert_eq!(project.path.as_deref(), Some("/tmp/a.hgisproj"));
    assert_eq!(project.crs.as_deref(), Some("EPSG:4490"));
}

#[test]
fn layer_lifecycle_and_events() {
    let mut session = test_session();
    let first = session.add_layer("道路").expect("添加道路");
    let second = session.add_layer("河流").expect("添加河流");
    assert_eq!((first, second), (1, 2));
    assert_eq!(session.next_layer_id(), 3);
    let ids: Vec<LayerId> = session.layers().iter().map(|layer| layer.id).collect();
    assert_eq!(ids, vec![1, 2]);
    assert_eq!(
        session.layer(2).map(|layer| layer.name.as_str()),
        Some("河流")
    );
    assert!(session.layer(99).is_none());
    assert_eq!(
        session.events()[0],
        EngineEvent::LayerAdded {
            layer: LayerEntry::new(1, "道路").expect("图层"),
            index: 0,
        }
    );

    // push_layer 保留 id/source/symbol/visible，并推进 ID 分配器
    let entry = LayerEntry::new(5, "地块")
        .expect("图层")
        .with_source("data.gpkg")
        .with_symbol("sym-01")
        .with_visible(false);
    session.push_layer(entry.clone()).expect("追加图层");
    assert_eq!(session.layers().len(), 3);
    assert_eq!(session.layers()[2], entry);
    assert_eq!(session.next_layer_id(), 6);

    session.set_visibility(1, false).expect("隐藏图层");
    assert!(!session.layer(1).expect("图层").visible);
    assert_eq!(
        session.events().last(),
        Some(&EngineEvent::VisibilityChanged {
            layer_id: 1,
            visible: false,
        })
    );

    session.reorder_layer(2, 0).expect("重排");
    let ids: Vec<LayerId> = session.layers().iter().map(|layer| layer.id).collect();
    assert_eq!(ids, vec![2, 1, 5]);
    session.reorder_layer(1, 2).expect("重排到末尾");
    let ids: Vec<LayerId> = session.layers().iter().map(|layer| layer.id).collect();
    assert_eq!(ids, vec![2, 5, 1]);

    session.remove_layer(2).expect("删除图层");
    let ids: Vec<LayerId> = session.layers().iter().map(|layer| layer.id).collect();
    assert_eq!(ids, vec![5, 1]);
    // 事件日志：2 次新增 + 1 次 push + 可见性 + 2 次重排 + 删除
    assert_eq!(session.events().len(), 7);
    assert_eq!(
        session.events()[6],
        EngineEvent::LayerRemoved { layer_id: 2 }
    );
}

#[test]
fn invalid_events_leave_state_unchanged() {
    let mut session = test_session();
    session.add_layer("A").expect("A");
    session.add_layer("B").expect("B");
    session.select_features(1, vec![1, 2]).expect("选择");
    let before = session.snapshot();
    let events_before = session.events().len();

    let invalid_events = vec![
        // 重复 ID
        EngineEvent::LayerAdded {
            layer: LayerEntry::new(1, "重复").expect("图层"),
            index: 0,
        },
        // 插入位置越界
        EngineEvent::LayerAdded {
            layer: LayerEntry::new(9, "越界").expect("图层"),
            index: 3,
        },
        // 空名称
        EngineEvent::LayerAdded {
            layer: LayerEntry {
                id: 10,
                name: "  ".to_string(),
                source: None,
                symbol: None,
                visible: true,
            },
            index: 0,
        },
        // 图层不存在
        EngineEvent::LayerRemoved { layer_id: 99 },
        EngineEvent::LayerReordered {
            layer_id: 99,
            index: 0,
        },
        EngineEvent::VisibilityChanged {
            layer_id: 99,
            visible: false,
        },
        // 重排位置越界（移除后长度为 1，index 须 < 1）
        EngineEvent::LayerReordered {
            layer_id: 1,
            index: 2,
        },
        // 选择集引用不存在的图层
        EngineEvent::SelectionChanged {
            active_layer: Some(99),
            selected: BTreeMap::new(),
        },
        EngineEvent::SelectionChanged {
            active_layer: None,
            selected: BTreeMap::from([(99, vec![1])]),
        },
        // 视图参数非法
        EngineEvent::ViewChanged {
            view: ViewState {
                scale: 0.0,
                ..view(0.0, 1.0)
            },
        },
        EngineEvent::ViewChanged {
            view: ViewState {
                center_x: f64::NAN,
                ..view(0.0, 1.0)
            },
        },
        EngineEvent::ViewChanged {
            view: ViewState {
                viewport_width: -1.0,
                ..view(0.0, 1.0)
            },
        },
        // 载入工程：空名称 / 重复 ID
        EngineEvent::ProjectLoaded {
            project: Project {
                name: String::new(),
                path: None,
                crs: None,
            },
            layers: Vec::new(),
            view: ViewState::default(),
        },
        EngineEvent::ProjectLoaded {
            project: Project::new("P").expect("工程"),
            layers: vec![
                LayerEntry::new(1, "X").expect("图层"),
                LayerEntry::new(1, "Y").expect("图层"),
            ],
            view: ViewState::default(),
        },
    ];

    for event in invalid_events {
        let result = session.apply(event.clone());
        assert!(result.is_err(), "应拒绝非法事件 {event:?}");
        assert_eq!(
            session.snapshot(),
            before,
            "失败事件不应改变状态：{event:?}"
        );
        assert_eq!(
            session.events().len(),
            events_before,
            "失败事件不应写入日志：{event:?}"
        );
    }
}

#[test]
fn remove_layer_cleans_selection_and_active_layer() {
    let mut session = test_session();
    session.add_layer("A").expect("A");
    session.add_layer("B").expect("B");

    session.select_features(1, vec![3, 1, 2, 2]).expect("选择");
    let selection = session.selection();
    assert_eq!(selection.active_layer, Some(1));
    assert_eq!(selection.selected.get(&1), Some(&vec![1, 2, 3]));
    assert_eq!(selection.feature_count(), 3);
    assert!(selection.contains(1, 2));
    assert!(!selection.contains(1, 9));
    assert!(!selection.is_empty());

    // 活动图层与选择都在被删图层上 → 一并清理
    session.remove_layer(1).expect("删除");
    assert!(session.selection().is_empty());
    assert_eq!(session.selection().active_layer, None);

    // 活动图层为另一图层时保留活动图层与其余选择
    let mut session = test_session();
    session.add_layer("A").expect("A");
    session.add_layer("B").expect("B");
    session
        .set_selection(Some(2), BTreeMap::from([(1, vec![7]), (2, vec![8])]))
        .expect("选择");
    session.remove_layer(1).expect("删除");
    assert_eq!(session.selection().active_layer, Some(2));
    assert_eq!(session.selection().selected.get(&2), Some(&vec![8]));
    assert!(!session.selection().selected.contains_key(&1));
}

#[test]
fn selection_normalization_and_validation() {
    let mut session = test_session();
    session.add_layer("A").expect("A");
    session.add_layer("B").expect("B");

    // 要素 ID 排序去重、空列表不保留
    session
        .set_selection(
            Some(1),
            BTreeMap::from([(1, vec![5, 3, 3, 1]), (2, vec![])]),
        )
        .expect("设置选择");
    let selection = session.selection();
    assert_eq!(selection.selected.get(&1), Some(&vec![1, 3, 5]));
    assert!(!selection.selected.contains_key(&2));
    assert_eq!(selection.feature_count(), 3);

    // select_features 清空其他图层选择
    session.select_features(2, vec![9, 9]).expect("选择");
    assert_eq!(session.selection().active_layer, Some(2));
    assert_eq!(session.selection().selected.len(), 1);
    assert_eq!(session.selection().selected.get(&2), Some(&vec![9]));

    session.clear_selection().expect("清空");
    assert!(session.selection().is_empty());
    assert_eq!(session.selection().active_layer, None);

    // 活动图层或选择集引用不存在的图层 → 报错
    assert!(session.set_selection(Some(99), BTreeMap::new()).is_err());
    assert!(
        session
            .set_selection(None, BTreeMap::from([(99, vec![1])]))
            .is_err()
    );
    assert!(session.select_features(99, vec![1]).is_err());
}

#[test]
fn view_state_validation() {
    assert!(ViewState::default().validate().is_ok());
    assert!(view(10.0, 2.0).validate().is_ok());

    let invalid = [
        ViewState {
            center_x: f64::NAN,
            ..view(0.0, 1.0)
        },
        ViewState {
            center_y: f64::INFINITY,
            ..view(0.0, 1.0)
        },
        ViewState {
            scale: 0.0,
            ..view(0.0, 1.0)
        },
        ViewState {
            scale: -2.0,
            ..view(0.0, 1.0)
        },
        ViewState {
            rotation: f64::NAN,
            ..view(0.0, 1.0)
        },
        ViewState {
            viewport_width: -1.0,
            ..view(0.0, 1.0)
        },
        ViewState {
            viewport_height: f64::NAN,
            ..view(0.0, 1.0)
        },
    ];
    for state in invalid {
        assert!(state.validate().is_err(), "应拒绝 {state:?}");
    }

    let mut session = test_session();
    let before = session.view();
    for state in invalid {
        assert!(session.set_view(state).is_err());
    }
    assert_eq!(session.view(), before);
    assert!(session.events().is_empty());

    session.set_view(view(12.0, 3.0)).expect("设置视图");
    assert_eq!(session.view(), view(12.0, 3.0));
    assert_eq!(
        session.events().last(),
        Some(&EngineEvent::ViewChanged {
            view: view(12.0, 3.0)
        })
    );
}

#[test]
fn project_loaded_resets_state_and_layer_ids() {
    let mut session = test_session();
    session.add_layer("旧图层").expect("旧图层");
    session.select_features(1, vec![1]).expect("选择");

    let layers = vec![
        LayerEntry::new(5, "A").expect("A"),
        LayerEntry::new(9, "B").expect("B"),
    ];
    let new_view = view(3.0, 4.0);
    session
        .load_project(
            Project::new("新工程").expect("工程").with_crs("EPSG:4490"),
            layers.clone(),
            new_view,
        )
        .expect("载入工程");
    assert_eq!(session.project().name, "新工程");
    assert_eq!(session.project().crs.as_deref(), Some("EPSG:4490"));
    assert_eq!(session.layers(), layers.as_slice());
    assert!(session.selection().is_empty(), "载入工程应清空选择");
    assert_eq!(session.view(), new_view);
    assert_eq!(session.next_layer_id(), 10);
    assert_eq!(session.add_layer("C").expect("C"), 10);
    assert_eq!(
        session.events().last(),
        Some(&EngineEvent::LayerAdded {
            layer: LayerEntry::new(10, "C").expect("图层"),
            index: 2,
        })
    );
}

#[test]
fn replay_from_scratch_matches_snapshot() {
    let mut session = test_session();
    let initial = session.snapshot();

    session.add_layer("道路").expect("道路");
    session.add_layer("河流").expect("河流");
    session
        .push_layer(
            LayerEntry::new(7, "地块")
                .expect("地块")
                .with_source("parcels.gpkg"),
        )
        .expect("地块");
    session.set_visibility(2, false).expect("隐藏");
    session.reorder_layer(7, 0).expect("重排");
    session.select_features(1, vec![4, 2, 4]).expect("选择");
    session.set_view(view(5.0, 1.5)).expect("视图");
    session.remove_layer(2).expect("删除");

    let snapshot = session.snapshot();
    let events = session.events().to_vec();
    let replayed = Session::replay(&initial, &events).expect("重放");
    assert_eq!(replayed.snapshot(), snapshot, "重放结果应与原会话快照一致");
    assert_eq!(
        replayed, session,
        "重放会话应与原会话完全一致（含事件日志）"
    );
}

#[test]
fn replay_from_mid_snapshot_continues() {
    let mut session = test_session();
    session.add_layer("A").expect("A");
    session.add_layer("B").expect("B");
    session.select_features(1, vec![1]).expect("选择");

    let mid_snapshot = session.snapshot();
    let mid_event_count = session.events().len();

    session.set_visibility(1, false).expect("隐藏");
    session.add_layer("C").expect("C");
    session.clear_selection().expect("清空选择");
    session.reorder_layer(2, 0).expect("重排");
    session.set_view(view(9.0, 0.5)).expect("视图");

    let full_snapshot = session.snapshot();
    let remaining = &session.events()[mid_event_count..];
    let replayed = Session::replay(&mid_snapshot, remaining).expect("续放");
    assert_eq!(replayed.snapshot(), full_snapshot);
    assert_eq!(replayed.events(), remaining);
}

#[test]
fn replay_and_snapshot_validation_reject_invalid_input() {
    let mut session = test_session();
    session.add_layer("A").expect("A");
    session.add_layer("B").expect("B");
    let snapshot = session.snapshot();

    // 事件序列非法（删除不存在的图层 / 重复新增）
    let bad_events = vec![
        EngineEvent::LayerRemoved { layer_id: 99 },
        EngineEvent::LayerAdded {
            layer: LayerEntry::new(1, "重复").expect("图层"),
            index: 0,
        },
    ];
    for event in bad_events {
        assert!(Session::replay(&snapshot, std::slice::from_ref(&event)).is_err());
    }

    // 快照非法：重复图层 ID
    let mut dup = snapshot.clone();
    dup.layers.push(LayerEntry::new(1, "重复").expect("图层"));
    assert!(Session::from_snapshot(&dup).is_err());

    // 快照非法：活动图层不存在
    let mut bad_active = snapshot.clone();
    bad_active.selection.active_layer = Some(99);
    assert!(Session::from_snapshot(&bad_active).is_err());

    // 快照非法：选择集引用不存在的图层
    let mut bad_selected = snapshot.clone();
    bad_selected.selection.selected.insert(99, vec![1]);
    assert!(Session::from_snapshot(&bad_selected).is_err());

    // 快照非法：next_layer_id 小于最大 ID + 1 / 为 0
    let mut bad_next = snapshot.clone();
    bad_next.next_layer_id = 2;
    assert!(Session::from_snapshot(&bad_next).is_err());
    let mut zero_next = snapshot.clone();
    zero_next.next_layer_id = 0;
    assert!(Session::from_snapshot(&zero_next).is_err());

    // 快照非法：工程名为空 / 视图非法
    let mut bad_project = snapshot.clone();
    bad_project.project.name.clear();
    assert!(Session::from_snapshot(&bad_project).is_err());
    let mut bad_view = snapshot.clone();
    bad_view.view.scale = 0.0;
    assert!(Session::from_snapshot(&bad_view).is_err());

    // 快照中的选择集会被规范化（乱序/重复/空列表）
    let mut unsorted = snapshot.clone();
    unsorted.selection.active_layer = Some(1);
    unsorted.selection.selected.insert(1, vec![5, 3, 3, 1]);
    unsorted.selection.selected.insert(2, vec![]);
    let restored = Session::from_snapshot(&unsorted).expect("规范化");
    assert_eq!(restored.selection().selected.get(&1), Some(&vec![1, 3, 5]));
    assert!(!restored.selection().selected.contains_key(&2));
}

#[test]
fn snapshot_and_events_serde_round_trip() {
    let mut session = test_session();
    session.add_layer("道路").expect("道路");
    session.add_layer("河流").expect("河流");
    session.select_features(1, vec![2, 1]).expect("选择");
    session.set_view(view(1.5, 2.5)).expect("视图");

    // 快照 JSON 往返
    let snapshot = session.snapshot();
    let json = serde_json::to_string(&snapshot).expect("序列化快照");
    let decoded: StateSnapshot = serde_json::from_str(&json).expect("反序列化快照");
    assert_eq!(decoded, snapshot);
    let restored = Session::from_snapshot(&decoded).expect("恢复会话");
    assert_eq!(restored.snapshot(), snapshot);

    // 事件 JSON 往返后重放结果一致
    let events_json = serde_json::to_string(session.events()).expect("序列化事件");
    assert!(
        events_json.contains("LayerAdded"),
        "事件 JSON 应含事件名：{events_json}"
    );
    let decoded_events: Vec<EngineEvent> =
        serde_json::from_str(&events_json).expect("反序列化事件");
    assert_eq!(decoded_events, session.events());
    let initial = test_session();
    let replayed = Session::replay(&initial.snapshot(), &decoded_events).expect("重放");
    assert_eq!(replayed.snapshot(), snapshot);
}

#[test]
fn events_are_non_exhaustive_matchable_with_wildcard() {
    let event = EngineEvent::VisibilityChanged {
        layer_id: 1,
        visible: true,
    };
    let label = match &event {
        EngineEvent::ProjectLoaded { .. } => "loaded",
        EngineEvent::LayerAdded { .. } => "added",
        EngineEvent::LayerRemoved { .. } => "removed",
        _ => "other",
    };
    assert_eq!(label, "other", "后续新增事件时通配分支保持兼容");
}
