use std::sync::Mutex;

use super::*;

/// 测试用监听器：记录收到的事件与批次大小。
struct Collector {
    events: Mutex<Vec<EngineEventDto>>,
    batches: Mutex<Vec<usize>>,
}

impl Collector {
    fn new() -> Arc<Self> {
        Arc::new(Self {
            events: Mutex::new(Vec::new()),
            batches: Mutex::new(Vec::new()),
        })
    }

    fn events(&self) -> Vec<EngineEventDto> {
        self.events.lock().unwrap().clone()
    }

    fn batches(&self) -> Vec<usize> {
        self.batches.lock().unwrap().clone()
    }

    fn clear(&self) {
        self.events.lock().unwrap().clear();
        self.batches.lock().unwrap().clear();
    }
}

impl EngineEventListener for Collector {
    fn on_events(&self, events: Vec<EngineEventDto>) {
        self.batches.lock().unwrap().push(events.len());
        self.events.lock().unwrap().extend(events);
    }
}

fn add_layer(engine: &Engine, name: &str) -> Result<CommandResultDto, FfiError> {
    engine.execute(
        "layer.add".to_string(),
        format!(r#"{{"name": "{name}"}}"#),
        false,
    )
}

#[test]
fn default_engine_state_and_commands() {
    let engine = Engine::new().expect("引擎");
    assert_eq!(engine.project().unwrap().name, "未命名工程");
    assert!(engine.project().unwrap().path.is_none());
    assert!(engine.layers().unwrap().is_empty());
    let selection = engine.selection().unwrap();
    assert_eq!(selection.active_layer, None);
    assert!(selection.selected.is_empty());
    let view = engine.view().unwrap();
    assert_eq!(view.scale, 1.0);
    assert_eq!(view.viewport_width, 0.0);

    let history = engine.history().unwrap();
    assert!(!history.can_undo);
    assert!(!history.can_redo);
    assert_eq!(history.undo_label, None);
    assert_eq!(history.undo_depth, 0);

    let commands = engine.commands();
    assert_eq!(commands.len(), 7, "7 个内置命令");
    let remove = commands
        .iter()
        .find(|info| info.id == "layer.remove")
        .expect("layer.remove");
    assert!(remove.requires_confirmation);
    assert!(!remove.title.is_empty());
    let add = commands
        .iter()
        .find(|info| info.id == "layer.add")
        .expect("layer.add");
    assert_eq!(add.title, "添加图层");
    assert_eq!(add.category, "layer");
    assert_eq!(add.params.len(), 4, "layer.add 参数字段");
    let name = add
        .params
        .iter()
        .find(|field| field.name == "name")
        .expect("name");
    assert_eq!(name.kind, "string");
    assert!(name.required);
    assert_eq!(name.default_json, None);
    let visible = add
        .params
        .iter()
        .find(|field| field.name == "visible")
        .expect("visible");
    assert_eq!(visible.kind, "boolean");
    assert!(!visible.required);
    assert_eq!(visible.default_json.as_deref(), Some("true"));
    let select = commands
        .iter()
        .find(|info| info.id == "layer.select_features")
        .expect("layer.select_features");
    let ids = select
        .params
        .iter()
        .find(|field| field.name == "feature_ids")
        .expect("feature_ids");
    assert_eq!(ids.kind, "array:integer");
    assert_eq!(engine.listener_count(), 0);
}

#[test]
fn execute_add_layer_publishes_event_and_updates_state() {
    let engine = Engine::new().expect("引擎");
    let collector = Collector::new();
    let subscription = engine.subscribe(collector.clone());
    assert_eq!(engine.listener_count(), 1);

    let result = add_layer(&engine, "道路").expect("添加图层");
    assert_eq!(result.command_id, "layer.add");
    assert_eq!(result.events.len(), 1);
    match &result.events[0] {
        EngineEventDto::LayerAdded { layer, index } => {
            assert_eq!(layer.id, 1);
            assert_eq!(layer.name, "道路");
            assert!(layer.visible);
            assert_eq!(*index, 0);
        }
        other => panic!("期望 LayerAdded，实际 {other:?}"),
    }
    assert!(
        result
            .value_json
            .as_deref()
            .is_some_and(|json| json.contains("\"layer_id\":1")),
        "返回值应含 layer_id：{:?}",
        result.value_json
    );
    assert!(result.history.can_undo);
    assert_eq!(result.history.undo_label.as_deref(), Some("添加图层"));
    assert_eq!(result.history.undo_depth, 1);

    let layers = engine.layers().unwrap();
    assert_eq!(layers.len(), 1);
    assert_eq!(layers[0].name, "道路");

    let received = collector.events();
    assert_eq!(received.len(), 1);
    assert_eq!(received[0], result.events[0]);
    assert_eq!(collector.batches(), vec![1]);
    assert!(engine.unsubscribe(subscription));
    assert_eq!(engine.listener_count(), 0);
}

#[test]
fn layer_remove_requires_confirmation_and_keeps_state() {
    let engine = Engine::new().expect("引擎");
    let collector = Collector::new();
    engine.subscribe(collector.clone());
    add_layer(&engine, "道路").expect("添加图层");
    collector.clear();
    let before = engine.history().unwrap();

    let err = engine
        .execute(
            "layer.remove".to_string(),
            r#"{"layer_id": 1}"#.to_string(),
            false,
        )
        .expect_err("未确认应拒绝");
    assert!(
        matches!(&err, FfiError::InvalidInput(message) if message.contains("需要确认")),
        "实际错误：{err:?}"
    );
    assert_eq!(engine.layers().unwrap().len(), 1, "失败不应改变状态");
    assert_eq!(engine.history().unwrap(), before, "失败不应留下历史");
    assert!(collector.events().is_empty(), "失败不应推送事件");

    let result = engine
        .execute(
            "layer.remove".to_string(),
            r#"{"layer_id": 1}"#.to_string(),
            true,
        )
        .expect("确认后删除");
    assert_eq!(result.events.len(), 1);
    assert!(matches!(
        result.events[0],
        EngineEventDto::LayerRemoved { layer_id: 1 }
    ));
    assert!(engine.layers().unwrap().is_empty());
    assert_eq!(collector.events().len(), 1);
    assert!(result.history.can_undo, "删除操作本身可撤销");
    assert_eq!(result.history.undo_label.as_deref(), Some("删除图层"));
    assert_eq!(result.history.undo_depth, 2, "添加 + 删除两条历史");
}

#[test]
fn remove_layer_cleans_projected_selection() {
    let engine = Engine::new().expect("引擎");
    add_layer(&engine, "A").expect("A");
    add_layer(&engine, "B").expect("B");
    engine
        .execute(
            "layer.select_features".to_string(),
            r#"{"layer_id": 1, "feature_ids": [7, 9]}"#.to_string(),
            false,
        )
        .expect("选择");
    assert_eq!(engine.selection().unwrap().active_layer, Some(1));

    engine
        .execute(
            "layer.remove".to_string(),
            r#"{"layer_id": 1}"#.to_string(),
            true,
        )
        .expect("删除");
    let selection = engine.selection().unwrap();
    assert_eq!(selection.active_layer, None);
    assert!(selection.selected.is_empty());
    assert_eq!(engine.layers().unwrap().len(), 1);
}

#[test]
fn parameter_and_command_errors_are_readable() {
    let engine = Engine::new().expect("引擎");
    add_layer(&engine, "A").expect("A");

    let unknown = engine
        .execute("no.such".to_string(), "{}".to_string(), false)
        .expect_err("未知命令");
    assert!(
        matches!(&unknown, FfiError::InvalidInput(message) if message.contains("未知命令")),
        "{unknown:?}"
    );

    let missing = engine
        .execute(
            "layer.set_visibility".to_string(),
            r#"{"layer_id": 1}"#.to_string(),
            false,
        )
        .expect_err("缺少参数");
    assert!(
        matches!(&missing, FfiError::InvalidInput(message) if message.contains("参数错误")),
        "{missing:?}"
    );

    let bad_json = engine
        .execute("layer.add".to_string(), "{oops".to_string(), false)
        .expect_err("非法 JSON");
    assert!(
        matches!(&bad_json, FfiError::InvalidInput(message) if message.contains("不是合法 JSON")),
        "{bad_json:?}"
    );

    let not_object = engine
        .execute("layer.add".to_string(), "[]".to_string(), false)
        .expect_err("非对象参数");
    assert!(
        matches!(&not_object, FfiError::InvalidInput(message) if message.contains("必须是 JSON 对象")),
        "{not_object:?}"
    );

    let absent_layer = engine
        .execute(
            "layer.set_visibility".to_string(),
            r#"{"layer_id": 99, "visible": true}"#.to_string(),
            false,
        )
        .expect_err("图层不存在");
    assert!(
        matches!(&absent_layer, FfiError::InvalidInput(message) if message.contains("99")),
        "{absent_layer:?}"
    );

    let invalid_view = engine
        .execute(
            "view.set".to_string(),
            r#"{"scale": -1.0}"#.to_string(),
            false,
        )
        .expect_err("非法缩放");
    assert!(matches!(invalid_view, FfiError::InvalidInput(_)));

    // 空参数串等价于空对象：layer.add 缺少必填 name 仍应报参数错误
    let empty = engine
        .execute("layer.add".to_string(), String::new(), false)
        .expect_err("空参数");
    assert!(
        matches!(&empty, FfiError::InvalidInput(message) if message.contains("参数错误")),
        "{empty:?}"
    );
}

#[test]
fn undo_redo_publish_inverse_and_original_events() {
    let engine = Engine::new().expect("引擎");
    let collector = Collector::new();
    engine.subscribe(collector.clone());
    add_layer(&engine, "A").expect("A");
    add_layer(&engine, "B").expect("B");
    collector.clear();

    let undone = engine.undo().expect("撤销").expect("有可撤销记录");
    assert_eq!(undone.action, "undo");
    assert_eq!(undone.label, "添加图层");
    assert_eq!(undone.events.len(), 1);
    assert!(matches!(
        undone.events[0],
        EngineEventDto::LayerRemoved { layer_id: 2 }
    ));
    assert_eq!(engine.layers().unwrap().len(), 1);
    assert!(undone.history.can_undo);
    assert!(undone.history.can_redo);
    assert_eq!(undone.history.redo_label.as_deref(), Some("添加图层"));
    assert_eq!(collector.events(), undone.events, "撤销推送逆事件");

    collector.clear();
    let redone = engine.redo().expect("重做").expect("有可重做记录");
    assert_eq!(redone.action, "redo");
    assert_eq!(redone.events.len(), 1);
    match &redone.events[0] {
        EngineEventDto::LayerAdded { layer, index } => {
            assert_eq!(layer.id, 2);
            assert_eq!(layer.name, "B");
            assert_eq!(*index, 1);
        }
        other => panic!("期望 LayerAdded，实际 {other:?}"),
    }
    assert_eq!(engine.layers().unwrap().len(), 2);
    assert!(!redone.history.can_redo);
    assert_eq!(collector.events(), redone.events, "重做推送原事件");

    engine.undo().expect("撤销");
    let last = engine.undo().expect("撤销").expect("还有一条");
    assert_eq!(last.events.len(), 1);
    assert!(engine.layers().unwrap().is_empty());
    assert_eq!(engine.undo().expect("再撤销"), None, "无记录返回 None");
    assert_eq!(
        engine.redo().expect("重做").map(|r| r.events.len()),
        Some(1)
    );
}

#[test]
fn selection_and_view_events_round_trip() {
    let engine = Engine::new().expect("引擎");
    let collector = Collector::new();
    engine.subscribe(collector.clone());
    add_layer(&engine, "A").expect("A");
    collector.clear();

    let selected = engine
        .execute(
            "layer.select_features".to_string(),
            r#"{"layer_id": 1, "feature_ids": [5, 3, 5]}"#.to_string(),
            false,
        )
        .expect("选择");
    match &selected.events[0] {
        EngineEventDto::SelectionChanged {
            active_layer,
            selected,
        } => {
            assert_eq!(*active_layer, Some(1));
            assert_eq!(selected.len(), 1);
            assert_eq!(selected[0].layer_id, 1);
            assert_eq!(selected[0].feature_ids, vec![5, 3, 5], "事件记录原始入参");
        }
        other => panic!("期望 SelectionChanged，实际 {other:?}"),
    }
    let state = engine.selection().unwrap();
    assert_eq!(state.active_layer, Some(1));
    assert_eq!(state.selected[0].feature_ids, vec![3, 5], "状态已规范化");

    let view = engine
        .execute(
            "view.set".to_string(),
            r#"{"center_x": 10.0, "scale": 2.0, "viewport_width": 800.0}"#.to_string(),
            false,
        )
        .expect("视图");
    match &view.events[0] {
        EngineEventDto::ViewChanged { view } => {
            assert_eq!(view.center_x, 10.0);
            assert_eq!(view.scale, 2.0);
            assert_eq!(view.viewport_width, 800.0);
            assert_eq!(view.viewport_height, 0.0);
        }
        other => panic!("期望 ViewChanged，实际 {other:?}"),
    }
    assert_eq!(engine.view().unwrap().scale, 2.0);
    assert_eq!(collector.events().len(), 2);
}

#[test]
fn open_file_publishes_project_crs_changed_and_round_trips() {
    let engine = Engine::new().expect("引擎");
    let fixture = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("..")
        .join("hgis-engine")
        .join("tests")
        .join("fixtures")
        .join("sample.geojson");
    let params = format!(r#"{{"path": "{}"}}"#, fixture.to_string_lossy());
    let result = engine
        .execute("layer.open_file".to_string(), params, false)
        .expect("打开 GeoJSON");
    assert_eq!(result.command_id, "layer.open_file");
    assert!(
        result.events.iter().any(|event| matches!(
            event,
            EngineEventDto::ProjectCrsChanged { crs: Some(crs) } if crs == "EPSG:4326"
        )),
        "应发布 ProjectCrsChanged：{:?}",
        result.events
    );
    assert!(
        result
            .events
            .iter()
            .any(|event| matches!(event, EngineEventDto::LayerAdded { .. }))
    );
    assert_eq!(engine.project().unwrap().crs.as_deref(), Some("EPSG:4326"));

    let undone = engine.undo().expect("撤销").expect("有记录");
    assert!(
        undone
            .events
            .iter()
            .any(|event| matches!(event, EngineEventDto::ProjectCrsChanged { crs: None })),
        "撤销应还原工程 CRS：{:?}",
        undone.events
    );
    assert_eq!(engine.project().unwrap().crs, None);
    assert!(engine.layers().unwrap().is_empty());
}

#[test]
fn unsubscribe_stops_delivery() {
    let engine = Engine::new().expect("引擎");
    let first = Collector::new();
    let second = Collector::new();
    let first_id = engine.subscribe(first.clone());
    let second_id = engine.subscribe(second.clone());
    assert_eq!(engine.listener_count(), 2);

    assert!(engine.unsubscribe(first_id));
    assert!(!engine.unsubscribe(first_id), "重复取消返回 false");
    assert!(!engine.unsubscribe(999), "未知订阅返回 false");
    assert_eq!(engine.listener_count(), 1);

    add_layer(&engine, "A").expect("A");
    assert!(first.events().is_empty(), "已取消订阅不再收到事件");
    assert_eq!(second.events().len(), 1);
    assert!(engine.unsubscribe(second_id));
    assert_eq!(engine.listener_count(), 0);
}
