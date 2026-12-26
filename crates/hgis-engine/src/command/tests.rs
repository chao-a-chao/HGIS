use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use serde_json::json;

use super::*;
use crate::session::Project;

fn test_session() -> Session {
    Session::new(Project::new("命令测试").expect("工程")).expect("会话")
}

fn id(text: &str) -> CommandId {
    CommandId::new(text).expect("命令 ID")
}

fn bus() -> CommandBus {
    CommandBus::with_builtins().expect("总线")
}

fn collect_events(bus: &CommandBus) -> (u64, Arc<Mutex<Vec<EngineEvent>>>) {
    let events = Arc::new(Mutex::new(Vec::new()));
    let sink = Arc::clone(&events);
    let listener = bus.subscribe(Arc::new(move |event| {
        sink.lock().expect("事件锁").push(event.clone());
    }));
    (listener, events)
}

#[test]
fn command_id_validation_and_serde() {
    let add = id("layer.add");
    assert_eq!(add.as_str(), "layer.add");
    assert_eq!(add.to_string(), "layer.add");
    assert_eq!("layer.add".parse::<CommandId>().expect("解析"), add);
    assert_eq!(String::from(add.clone()), "layer.add");
    assert!(CommandId::new("a".repeat(64)).is_ok());
    assert!(CommandId::new("a1._-b").is_ok());

    let bad = [
        "",
        "Layer.Add",
        "layer add",
        " layer",
        ".layer",
        "-x",
        "层.加",
    ];
    for text in bad {
        let err = CommandId::new(text).expect_err("应拒绝非法 ID");
        assert!(err.to_string().contains("非法命令 ID"), "{err}");
    }
    assert!(CommandId::new("a".repeat(65)).is_err());

    let json = serde_json::to_string(&add).expect("序列化");
    assert_eq!(json, "\"layer.add\"");
    let parsed: CommandId = serde_json::from_str(&json).expect("反序列化");
    assert_eq!(parsed, add);
    assert!(serde_json::from_str::<CommandId>("\"Bad Id\"").is_err());
}

#[test]
fn param_schema_validation_and_defaults() {
    let schema = ParamSchema::new(vec![
        ParamField::required(
            "name",
            ParamKind::String {
                min_len: Some(1),
                max_len: Some(8),
            },
        ),
        ParamField::required(
            "count",
            ParamKind::Integer {
                min: Some(1),
                max: Some(10),
            },
        ),
        ParamField::optional("ratio", ParamKind::number()).with_default(json!(0.5)),
        ParamField::optional("mode", ParamKind::enumeration(["fast", "safe"]))
            .with_default(json!("safe")),
        ParamField::optional("visible", ParamKind::boolean()).with_default(Value::Bool(true)),
        ParamField::optional("ids", ParamKind::array(ParamKind::integer())),
        ParamField::optional("note", ParamKind::string()),
    ]);
    assert!(schema.validate_definition().is_ok());

    let resolved = schema
        .prepare(&json!({"name": "道路", "count": 2}))
        .expect("校验通过");
    assert_eq!(
        resolved,
        json!({"name": "道路", "count": 2, "ratio": 0.5, "mode": "safe", "visible": true})
    );
    assert!(resolved.get("ids").is_none(), "无默认值的可选字段应省略");
    assert!(resolved.get("note").is_none());
    assert!(
        schema
            .validate(&json!({"name": "a", "count": 1, "ratio": 1, "ids": [1, 2]}))
            .is_ok(),
        "整数可作为 number 传入"
    );

    let err = schema
        .validate(&json!({"count": 2}))
        .expect_err("缺少必填字段");
    assert!(err.to_string().contains("params.name"), "{err}");
    assert!(err.to_string().contains("缺少必填字段"), "{err}");

    let cases = [
        (json!({"name": "", "count": 2}), "params.name"),
        (json!({"name": "123456789", "count": 2}), "params.name"),
        (json!({"name": "a", "count": 2.5}), "params.count"),
        (json!({"name": "a", "count": 0}), "params.count"),
        (json!({"name": "a", "count": 11}), "params.count"),
        (
            json!({"name": "a", "count": 2, "ratio": "高"}),
            "params.ratio",
        ),
        (
            json!({"name": "a", "count": 2, "mode": "turbo"}),
            "params.mode",
        ),
        (
            json!({"name": "a", "count": 2, "visible": "yes"}),
            "params.visible",
        ),
        (
            json!({"name": "a", "count": 2, "ids": [1, "x"]}),
            "params.ids[1]",
        ),
        (json!({"name": "a", "count": 2, "ids": 3}), "params.ids"),
        (json!({"name": "a", "count": 2, "extra": 1}), "params.extra"),
        (json!(["name"]), "JSON 对象"),
    ];
    for (params, needle) in cases {
        let err = schema.prepare(&params).expect_err("应校验失败");
        let text = err.to_string();
        assert!(text.contains(needle), "错误应包含 {needle}：{text}");
    }
    assert!(schema.validate(&json!(null)).is_err());
}

#[test]
fn schema_definition_validation() {
    let cases = [
        (
            ParamSchema::new(vec![
                ParamField::required("a", ParamKind::string()),
                ParamField::required("a", ParamKind::string()),
            ]),
            "重复",
        ),
        (
            ParamSchema::new(vec![ParamField::required("bad name", ParamKind::string())]),
            "非法字段名",
        ),
        (
            ParamSchema::new(vec![
                ParamField::required("a", ParamKind::string()).with_default(json!("x")),
            ]),
            "默认值",
        ),
        (
            ParamSchema::new(vec![
                ParamField::optional("a", ParamKind::integer()).with_default(json!("x")),
            ]),
            "默认值非法",
        ),
        (
            ParamSchema::new(vec![ParamField::required(
                "a",
                ParamKind::Integer {
                    min: Some(3),
                    max: Some(1),
                },
            )]),
            "大于",
        ),
        (
            ParamSchema::new(vec![ParamField::required(
                "a",
                ParamKind::String {
                    min_len: Some(3),
                    max_len: Some(1),
                },
            )]),
            "大于",
        ),
        (
            ParamSchema::new(vec![ParamField::required(
                "a",
                ParamKind::Number {
                    min: Some(f64::NAN),
                    max: None,
                },
            )]),
            "有限数",
        ),
        (
            ParamSchema::new(vec![ParamField::required(
                "a",
                ParamKind::enumeration(Vec::<String>::new()),
            )]),
            "不能为空",
        ),
        (
            ParamSchema::new(vec![ParamField::required(
                "a",
                ParamKind::array(ParamKind::enumeration(Vec::<String>::new())),
            )]),
            "不能为空",
        ),
    ];
    for (schema, needle) in cases {
        let err = schema.validate_definition().expect_err("应拒绝非法定义");
        assert!(err.contains(needle), "错误应包含 {needle}：{err}");
    }
}

#[test]
fn metadata_serialization_and_builtin_registry() {
    let registry = CommandRegistry::with_builtins().expect("内置命令");
    assert_eq!(registry.len(), 7);
    assert_eq!(
        registry.ids(),
        vec![
            id(builtin_ids::LAYER_ADD),
            id(builtin_ids::LAYER_REMOVE),
            id(builtin_ids::LAYER_REORDER),
            id(builtin_ids::LAYER_SET_VISIBILITY),
            id(builtin_ids::LAYER_SELECT_FEATURES),
            id(builtin_ids::LAYER_OPEN_FILE),
            id(builtin_ids::VIEW_SET),
        ]
    );

    let remove = registry
        .get(&id(builtin_ids::LAYER_REMOVE))
        .expect("remove")
        .metadata()
        .clone();
    assert!(remove.requires_confirmation, "删除图层需确认");
    assert!(remove.undoable);
    assert_eq!(remove.category, "layer");
    assert_eq!(remove.params.fields.len(), 1);
    assert_eq!(remove.params.fields[0].name, "layer_id");
    assert_eq!(
        remove.params.fields[0].kind,
        ParamKind::Integer {
            min: Some(1),
            max: None
        }
    );

    let add = registry
        .get(&id(builtin_ids::LAYER_ADD))
        .expect("add")
        .metadata()
        .clone();
    assert!(!add.requires_confirmation);
    assert_eq!(add.icon.as_deref(), Some("plus.square.on.square"));
    assert_eq!(add.params.fields.len(), 4);
    assert_eq!(add.params.fields[0].name, "name");
    assert!(add.params.fields[0].required);
    assert_eq!(add.params.fields[3].default, Some(Value::Bool(true)));

    let view_set = registry
        .get(&id(builtin_ids::VIEW_SET))
        .expect("view")
        .metadata()
        .clone();
    assert!(!view_set.undoable, "高频相机交互不进入撤销栈");

    let metadata = registry.metadata();
    let text = serde_json::to_string(&metadata).expect("序列化");
    assert!(text.contains("\"requires_confirmation\":true"));
    assert!(text.contains("\"type\":\"integer\""));
    let back: Vec<CommandMetadata> = serde_json::from_str(&text).expect("反序列化");
    assert_eq!(back, metadata, "元数据 JSON 往返应一致");

    // 缺省字段反序列化（兼容旧版 FFI/缓存）
    let minimal: CommandMetadata =
        serde_json::from_str(r#"{"id":"test.min","title":"最小","category":"test"}"#)
            .expect("最小元数据");
    assert!(minimal.params.fields.is_empty());
    assert!(!minimal.requires_confirmation);
    assert!(!minimal.undoable);
    assert!(minimal.description.is_empty());
}

#[test]
fn registry_register_query_and_duplicate() {
    let mut registry = CommandRegistry::new();
    assert!(registry.is_empty());
    let metadata = CommandMetadata::new(id("test.ping"), "Ping", "test")
        .with_description("返回 pong")
        .with_icon("bell");
    registry
        .register(CommandSpec::new(
            metadata.clone(),
            |_session, _params, _ctx| Ok(Some(json!("pong"))),
        ))
        .expect("注册");
    assert_eq!(registry.len(), 1);
    assert!(registry.contains(&id("test.ping")));
    assert!(registry.get(&id("test.missing")).is_none());
    assert_eq!(
        registry.get(&id("test.ping")).expect("存在").metadata(),
        &metadata
    );
    assert_eq!(registry.metadata(), vec![metadata.clone()]);

    let err = registry
        .register(CommandSpec::new(metadata, |_s, _p, _c| Ok(None)))
        .expect_err("重复注册");
    assert!(err.to_string().contains("已注册"), "{err}");

    let err = registry
        .register(CommandSpec::new(
            CommandMetadata::new(id("test.bad"), " ", "test"),
            |_s, _p, _c| Ok(None),
        ))
        .expect_err("空标题");
    assert!(err.to_string().contains("标题"), "{err}");

    let err = registry
        .register(CommandSpec::new(
            CommandMetadata::new(id("test.bad_params"), "坏参数", "test").with_params(
                ParamSchema::new(vec![
                    ParamField::required("a", ParamKind::string()).with_default(json!("x")),
                ]),
            ),
            |_s, _p, _c| Ok(None),
        ))
        .expect_err("坏参数定义");
    assert!(err.to_string().contains("默认值"), "{err}");
    assert_eq!(registry.len(), 1, "失败注册不应改变注册表");
}

#[test]
fn unknown_command_returns_clear_error() {
    let bus = bus();
    let mut session = test_session();
    let (_listener, events) = collect_events(&bus);

    let err = bus
        .execute(
            &mut session,
            &id("no.such"),
            json!({}),
            &ExecuteOptions::new(),
        )
        .expect_err("未知命令");
    assert!(matches!(err, HgisError::InvalidInput(_)));
    let text = err.to_string();
    assert!(text.contains("未知命令"), "{text}");
    assert!(text.contains("no.such"), "{text}");
    assert!(session.events().is_empty());
    assert!(events.lock().expect("锁").is_empty());

    let err = bus
        .execute_async(
            &mut session,
            &id("no.such"),
            json!({}),
            ExecuteOptions::new(),
        )
        .expect_err("未知命令（异步）");
    assert!(err.to_string().contains("未知命令"), "{err}");
    assert!(session.events().is_empty());
}

#[test]
fn sync_command_executes_and_publishes_events() {
    let bus = bus();
    let mut session = test_session();
    let (listener, events) = collect_events(&bus);

    let outcome = bus
        .execute(
            &mut session,
            &id(builtin_ids::LAYER_ADD),
            json!({"name": "道路"}),
            &ExecuteOptions::new(),
        )
        .expect("执行");
    assert_eq!(outcome.command_id, id(builtin_ids::LAYER_ADD));
    assert_eq!(outcome.value, Some(json!({"layer_id": 1})));
    assert!(!outcome.is_empty());
    assert_eq!(outcome.events.len(), 1);
    match &outcome.events[0] {
        EngineEvent::LayerAdded { layer, index } => {
            assert_eq!(layer.id, 1);
            assert_eq!(layer.name, "道路");
            assert!(layer.visible);
            assert_eq!(layer.source, None);
            assert_eq!(*index, 0);
        }
        other => panic!("期望 LayerAdded，实际 {other:?}"),
    }
    assert_eq!(session.layers().len(), 1);
    assert_eq!(session.layer(1).expect("图层 1").name, "道路");
    assert_eq!(*events.lock().expect("锁"), outcome.events);
    assert_eq!(bus.listener_count(), 1);

    // 可选参数 + 默认值
    let outcome = bus
        .execute(
            &mut session,
            &id(builtin_ids::LAYER_ADD),
            json!({"name": "河流", "source": "/data/river.gpkg", "symbol": "blue", "visible": false}),
            &ExecuteOptions::new(),
        )
        .expect("执行");
    assert_eq!(outcome.value, Some(json!({"layer_id": 2})));
    let layer = session.layer(2).expect("图层 2");
    assert_eq!(layer.source.as_deref(), Some("/data/river.gpkg"));
    assert_eq!(layer.symbol.as_deref(), Some("blue"));
    assert!(!layer.visible);

    // 退订后不再收到事件
    assert!(bus.unsubscribe(listener));
    assert!(!bus.unsubscribe(listener));
    assert_eq!(bus.listener_count(), 0);
    let received = events.lock().expect("锁").len();
    bus.execute(
        &mut session,
        &id(builtin_ids::LAYER_ADD),
        json!({"name": "边界"}),
        &ExecuteOptions::new(),
    )
    .expect("执行");
    assert_eq!(events.lock().expect("锁").len(), received);
}

#[test]
fn builtin_layer_lifecycle_commands() {
    let bus = bus();
    let mut session = test_session();
    let (_listener, events) = collect_events(&bus);

    bus.execute(
        &mut session,
        &id(builtin_ids::LAYER_ADD),
        json!({"name": "道路"}),
        &ExecuteOptions::new(),
    )
    .expect("add");
    bus.execute(
        &mut session,
        &id(builtin_ids::LAYER_ADD),
        json!({"name": "河流"}),
        &ExecuteOptions::new(),
    )
    .expect("add");

    let outcome = bus
        .execute(
            &mut session,
            &id(builtin_ids::LAYER_SET_VISIBILITY),
            json!({"layer_id": 2, "visible": false}),
            &ExecuteOptions::new(),
        )
        .expect("visibility");
    assert_eq!(
        outcome.events,
        vec![EngineEvent::VisibilityChanged {
            layer_id: 2,
            visible: false
        }]
    );
    assert!(!session.layer(2).expect("2").visible);

    let outcome = bus
        .execute(
            &mut session,
            &id(builtin_ids::LAYER_REORDER),
            json!({"layer_id": 2, "index": 0}),
            &ExecuteOptions::new(),
        )
        .expect("reorder");
    assert_eq!(
        outcome.events,
        vec![EngineEvent::LayerReordered {
            layer_id: 2,
            index: 0
        }]
    );
    assert_eq!(
        session
            .layers()
            .iter()
            .map(|layer| layer.id)
            .collect::<Vec<_>>(),
        vec![2, 1]
    );

    let outcome = bus
        .execute(
            &mut session,
            &id(builtin_ids::LAYER_SELECT_FEATURES),
            json!({"layer_id": 1, "feature_ids": [5, 3, 5]}),
            &ExecuteOptions::new(),
        )
        .expect("select");
    match &outcome.events[0] {
        EngineEvent::SelectionChanged {
            active_layer,
            selected,
        } => {
            assert_eq!(*active_layer, Some(1));
            assert_eq!(selected.get(&1), Some(&vec![5, 3, 5]), "事件记录原始入参");
        }
        other => panic!("期望 SelectionChanged，实际 {other:?}"),
    }
    // 会话状态中的选择集已规范化：排序去重
    assert_eq!(session.selection().feature_count(), 2);
    assert!(session.selection().contains(1, 3));
    assert!(session.selection().contains(1, 5));

    let outcome = bus
        .execute(
            &mut session,
            &id(builtin_ids::VIEW_SET),
            json!({"center_x": 10.0, "scale": 2.0}),
            &ExecuteOptions::new(),
        )
        .expect("view");
    assert_eq!(
        outcome.events,
        vec![EngineEvent::ViewChanged {
            view: ViewState {
                center_x: 10.0,
                center_y: 0.0,
                scale: 2.0,
                rotation: 0.0,
                viewport_width: 0.0,
                viewport_height: 0.0,
            }
        }]
    );
    assert_eq!(session.view().scale, 2.0);

    // 需确认命令：未确认拒绝
    let before = session.clone();
    let err = bus
        .execute(
            &mut session,
            &id(builtin_ids::LAYER_REMOVE),
            json!({"layer_id": 1}),
            &ExecuteOptions::new(),
        )
        .expect_err("需确认");
    assert!(err.to_string().contains("需要确认"), "{err}");
    assert_eq!(session, before);

    let outcome = bus
        .execute(
            &mut session,
            &id(builtin_ids::LAYER_REMOVE),
            json!({"layer_id": 1}),
            &ExecuteOptions::new().with_confirm(true),
        )
        .expect("remove");
    assert_eq!(
        outcome.events,
        vec![EngineEvent::LayerRemoved { layer_id: 1 }]
    );
    assert_eq!(session.layers().len(), 1);
    assert!(session.selection().is_empty());

    // 处理器内校验失败（scale <= 0）应回滚
    let before = session.clone();
    let err = bus
        .execute(
            &mut session,
            &id(builtin_ids::VIEW_SET),
            json!({"scale": 0.0}),
            &ExecuteOptions::new(),
        )
        .expect_err("非法缩放");
    assert!(err.to_string().contains("缩放"), "{err}");
    assert_eq!(session, before);

    assert_eq!(events.lock().expect("锁").len(), session.events().len());
}

#[test]
fn confirmation_required_commands_reject_without_confirm() {
    let bus = bus();
    let mut session = test_session();
    bus.execute(
        &mut session,
        &id(builtin_ids::LAYER_ADD),
        json!({"name": "道路"}),
        &ExecuteOptions::new(),
    )
    .expect("add");
    let (_listener, events) = collect_events(&bus);
    let before = session.clone();

    let err = bus
        .execute(
            &mut session,
            &id(builtin_ids::LAYER_REMOVE),
            json!({"layer_id": 1}),
            &ExecuteOptions::new(),
        )
        .expect_err("未确认");
    assert!(err.to_string().contains("需要确认"), "{err}");
    assert_eq!(session, before);
    assert!(events.lock().expect("锁").is_empty());

    let err = bus
        .execute_async(
            &mut session,
            &id(builtin_ids::LAYER_REMOVE),
            json!({"layer_id": 1}),
            ExecuteOptions::new(),
        )
        .expect_err("未确认（异步）");
    assert!(err.to_string().contains("需要确认"), "{err}");
    assert_eq!(session, before);

    // 非破坏性命令无需确认
    bus.execute(
        &mut session,
        &id(builtin_ids::LAYER_SET_VISIBILITY),
        json!({"layer_id": 1, "visible": false}),
        &ExecuteOptions::new(),
    )
    .expect("无需确认");
    assert_eq!(events.lock().expect("锁").len(), 1);
}

#[test]
fn schema_validation_failure_through_bus() {
    let bus = bus();
    let mut session = test_session();
    let cases = [
        (id(builtin_ids::LAYER_ADD), json!({}), "params.name"),
        (
            id(builtin_ids::LAYER_ADD),
            json!({"name": ""}),
            "params.name",
        ),
        (
            id(builtin_ids::LAYER_ADD),
            json!({"name": "道路", "visible": "是"}),
            "params.visible",
        ),
        (
            id(builtin_ids::LAYER_ADD),
            json!({"name": "道路", "unknown": 1}),
            "params.unknown",
        ),
        (
            id(builtin_ids::LAYER_REMOVE),
            json!({"layer_id": "abc"}),
            "params.layer_id",
        ),
        (
            id(builtin_ids::LAYER_SET_VISIBILITY),
            json!({"layer_id": 1}),
            "params.visible",
        ),
        (
            id(builtin_ids::LAYER_SELECT_FEATURES),
            json!({"layer_id": 1, "feature_ids": [1, -2]}),
            "params.feature_ids[1]",
        ),
    ];
    for (command, params, needle) in cases {
        let options = ExecuteOptions::new().with_confirm(true);
        let err = bus
            .execute(&mut session, &command, params, &options)
            .expect_err("应校验失败");
        let text = err.to_string();
        assert!(text.contains("参数错误"), "应说明参数错误：{text}");
        assert!(text.contains(needle), "应包含字段路径 {needle}：{text}");
    }
    assert!(session.events().is_empty());
    assert!(session.layers().is_empty());
}

#[test]
fn failed_handler_rolls_back_partial_changes() {
    let mut registry = CommandRegistry::with_builtins().expect("内置");
    registry
        .register(CommandSpec::new(
            CommandMetadata::new(id("test.partial"), "部分失败", "test").with_params(
                ParamSchema::new(vec![
                    ParamField::required("name", ParamKind::string()),
                    ParamField::required("fail", ParamKind::boolean()),
                ]),
            ),
            |session, params, _ctx| {
                let name = param_str(params, "name")?;
                session.add_layer(name)?;
                if param_bool(params, "fail")? {
                    return Err(HgisError::InvalidInput("模拟失败".to_string()));
                }
                Ok(None)
            },
        ))
        .expect("注册");
    registry
        .register(CommandSpec::new(
            CommandMetadata::new(id("test.panic"), "处理器 panic", "test"),
            |session: &mut Session,
             _params: &Value,
             _ctx: &CommandContext|
             -> Result<Option<Value>> {
                session.add_layer("半成品")?;
                panic!("模拟处理器 panic");
            },
        ))
        .expect("注册");
    let bus = CommandBus::new(registry);
    let mut session = test_session();
    session.add_layer("已有").expect("已有图层");
    let (_listener, events) = collect_events(&bus);
    let before = session.clone();

    let err = bus
        .execute(
            &mut session,
            &id("test.partial"),
            json!({"name": "新图层", "fail": true}),
            &ExecuteOptions::new(),
        )
        .expect_err("失败");
    assert!(err.to_string().contains("模拟失败"), "{err}");
    assert_eq!(session, before, "失败后状态与事件日志应完全回滚");
    assert_eq!(session.events().len(), 1);
    assert!(events.lock().expect("锁").is_empty(), "失败不应通知订阅者");

    let err = bus
        .execute(
            &mut session,
            &id("test.panic"),
            json!({}),
            &ExecuteOptions::new(),
        )
        .expect_err("panic");
    assert!(matches!(err, HgisError::Internal(_)));
    assert!(err.to_string().contains("panic"), "{err}");
    assert_eq!(session, before, "panic 后同样应回滚");
    assert!(events.lock().expect("锁").is_empty());

    let outcome = bus
        .execute(
            &mut session,
            &id("test.partial"),
            json!({"name": "新图层", "fail": false}),
            &ExecuteOptions::new(),
        )
        .expect("成功");
    assert_eq!(outcome.events.len(), 1);
    assert_eq!(session.layers().len(), 2);
    assert_eq!(session.layers()[1].name, "新图层");
    assert_eq!(events.lock().expect("锁").len(), 1);
}

#[test]
fn async_command_runs_and_reports_progress() {
    let mut registry = CommandRegistry::with_builtins().expect("内置");
    registry
        .register(CommandSpec::new(
            CommandMetadata::new(id("test.bulk_add"), "批量添加", "test").with_params(
                ParamSchema::new(vec![
                    ParamField::required(
                        "count",
                        ParamKind::Integer {
                            min: Some(1),
                            max: Some(100),
                        },
                    ),
                    ParamField::required("name", ParamKind::string()),
                ]),
            ),
            |session, params, ctx| {
                let count = param_u64(params, "count")?;
                let name = param_str(params, "name")?;
                for step in 0..count {
                    ctx.check_cancelled()?;
                    session.add_layer(format!("{name}-{step}"))?;
                    ctx.report_progress(step + 1, Some(count), format!("已添加 {}", step + 1));
                    std::thread::sleep(Duration::from_millis(2));
                }
                Ok(Some(json!({ "added": count })))
            },
        ))
        .expect("注册");
    let bus = CommandBus::new(registry);
    let mut session = test_session();
    let (_listener, published) = collect_events(&bus);
    let progress = Arc::new(Mutex::new(Vec::new()));
    let sink = Arc::clone(&progress);
    let options = ExecuteOptions::new()
        .with_progress(move |item| sink.lock().expect("进度锁").push(item.clone()));
    let mut handle = bus
        .execute_async(
            &mut session,
            &id("test.bulk_add"),
            json!({"count": 4, "name": "批量"}),
            options,
        )
        .expect("启动");
    assert_eq!(handle.command_id(), &id("test.bulk_add"));
    assert!(!handle.is_cancelled());
    assert!(session.layers().is_empty(), "完成前不应修改调用方会话");

    let outcome = handle.finish(&mut session).expect("完成");
    assert_eq!(outcome.value, Some(json!({"added": 4})));
    assert_eq!(outcome.events.len(), 4);
    assert_eq!(session.layers().len(), 4);
    assert_eq!(session.layers()[3].name, "批量-3");
    assert_eq!(session.events().len(), 4);

    let recorded = progress.lock().expect("进度锁").clone();
    assert_eq!(recorded.len(), 4);
    assert_eq!(recorded[3].current, 4);
    assert_eq!(recorded[3].total, Some(4));
    assert_eq!(recorded[3].message.as_deref(), Some("已添加 4"));
    assert_eq!(recorded[3].fraction(), Some(1.0));
    assert_eq!(recorded[3].percent(), Some(100.0));
    assert_eq!(handle.progress().expect("最新进度").current, 4);
    assert_eq!(published.lock().expect("锁").len(), 4);

    let err = handle.finish(&mut session).expect_err("重复等待");
    assert!(err.to_string().contains("已完成"), "{err}");
}

#[test]
fn async_cancellation_discards_result() {
    let mut registry = CommandRegistry::new();
    registry
        .register(CommandSpec::new(
            CommandMetadata::new(id("test.forever"), "长任务", "test"),
            |session, _params, ctx| {
                for step in 0..1000u64 {
                    ctx.check_cancelled()?;
                    ctx.report_progress(step, Some(1000), "处理中");
                    std::thread::sleep(Duration::from_millis(1));
                }
                session.add_layer("不应生效")?;
                Ok(None)
            },
        ))
        .expect("注册");
    let bus = CommandBus::new(registry);
    let mut session = test_session();
    let (_listener, published) = collect_events(&bus);

    let mut handle = bus
        .execute_async(
            &mut session,
            &id("test.forever"),
            json!({}),
            ExecuteOptions::new(),
        )
        .expect("启动");
    let mut waited = 0;
    while handle.progress().is_none() && waited < 500 {
        std::thread::sleep(Duration::from_millis(2));
        waited += 1;
    }
    assert!(handle.progress().is_some(), "应上报过进度");

    let before = session.clone();
    handle.cancel();
    assert!(handle.is_cancelled());
    let err = handle.finish(&mut session).expect_err("应取消");
    assert!(err.is_cancelled(), "错误应为 Cancelled：{err}");
    assert_eq!(session, before);
    assert!(session.events().is_empty());
    assert!(published.lock().expect("锁").is_empty());

    // 预先取消的令牌：execute_async 直接拒绝，不启动线程
    let token = CancellationToken::new();
    token.cancel();
    let err = bus
        .execute_async(
            &mut session,
            &id("test.forever"),
            json!({}),
            ExecuteOptions::new().with_cancel(token),
        )
        .expect_err("预取消");
    assert!(err.is_cancelled());
    assert_eq!(session, before);
}

#[test]
fn async_failure_leaves_session_untouched() {
    let mut registry = CommandRegistry::new();
    registry
        .register(CommandSpec::new(
            CommandMetadata::new(id("test.fail_async"), "异步失败", "test"),
            |session, _params, ctx| {
                session.add_layer("半成品")?;
                ctx.report_progress(1, Some(2), "即将失败");
                Err(HgisError::InvalidInput("异步失败".to_string()))
            },
        ))
        .expect("注册");
    let bus = CommandBus::new(registry);
    let mut session = test_session();
    let (_listener, published) = collect_events(&bus);

    let mut handle = bus
        .execute_async(
            &mut session,
            &id("test.fail_async"),
            json!({}),
            ExecuteOptions::new(),
        )
        .expect("启动");
    let err = handle.finish(&mut session).expect_err("应失败");
    assert!(err.to_string().contains("异步失败"), "{err}");
    assert!(session.layers().is_empty());
    assert!(session.events().is_empty());
    assert!(published.lock().expect("锁").is_empty());
    assert_eq!(handle.progress().expect("进度").current, 1);
}

#[test]
fn async_result_rejected_when_session_changed() {
    let gate = Arc::new(AtomicBool::new(false));
    let gate_worker = Arc::clone(&gate);
    let mut registry = CommandRegistry::with_builtins().expect("内置");
    registry
        .register(CommandSpec::new(
            CommandMetadata::new(id("test.gated"), "等待门", "test"),
            move |session, _params, ctx| {
                while !gate_worker.load(Ordering::SeqCst) {
                    ctx.check_cancelled()?;
                    std::thread::sleep(Duration::from_millis(1));
                }
                session.add_layer("异步图层")?;
                Ok(None)
            },
        ))
        .expect("注册");
    let bus = CommandBus::new(registry);
    let mut session = test_session();
    let (_listener, published) = collect_events(&bus);

    let mut handle = bus
        .execute_async(
            &mut session,
            &id("test.gated"),
            json!({}),
            ExecuteOptions::new(),
        )
        .expect("启动");
    // 异步命令运行期间同步修改会话
    bus.execute(
        &mut session,
        &id(builtin_ids::LAYER_ADD),
        json!({"name": "同步图层"}),
        &ExecuteOptions::new(),
    )
    .expect("同步");
    gate.store(true, Ordering::SeqCst);
    let err = handle.finish(&mut session).expect_err("过期结果应被拒绝");
    assert!(err.to_string().contains("过期"), "{err}");
    assert_eq!(session.layers().len(), 1);
    assert_eq!(session.layers()[0].name, "同步图层");
    assert_eq!(
        published.lock().expect("锁").len(),
        1,
        "只应收到同步命令的事件"
    );
}

#[test]
fn try_finish_polls_and_completes_once() {
    let gate = Arc::new(AtomicBool::new(false));
    let gate_worker = Arc::clone(&gate);
    let mut registry = CommandRegistry::new();
    registry
        .register(CommandSpec::new(
            CommandMetadata::new(id("test.gated"), "等待门", "test"),
            move |session, _params, ctx| {
                while !gate_worker.load(Ordering::SeqCst) {
                    ctx.check_cancelled()?;
                    std::thread::sleep(Duration::from_millis(1));
                }
                session.add_layer("异步图层")?;
                Ok(Some(json!(true)))
            },
        ))
        .expect("注册");
    let bus = CommandBus::new(registry);
    let mut session = test_session();
    let mut handle = bus
        .execute_async(
            &mut session,
            &id("test.gated"),
            json!({}),
            ExecuteOptions::new(),
        )
        .expect("启动");
    assert!(
        handle.try_finish(&mut session).expect("轮询").is_none(),
        "未完成时应返回 None"
    );
    assert!(session.layers().is_empty());

    gate.store(true, Ordering::SeqCst);
    let mut outcome = None;
    for _ in 0..500 {
        if let Some(result) = handle.try_finish(&mut session).expect("轮询") {
            outcome = Some(result);
            break;
        }
        std::thread::sleep(Duration::from_millis(1));
    }
    let outcome = outcome.expect("应完成");
    assert_eq!(outcome.events.len(), 1);
    assert_eq!(outcome.value, Some(json!(true)));
    assert_eq!(session.layers().len(), 1);

    let err = handle.try_finish(&mut session).expect_err("已完成");
    assert!(err.to_string().contains("已完成"), "{err}");
}

#[test]
fn dropped_async_handle_requests_cancel() {
    let started = Arc::new(AtomicBool::new(false));
    let started_worker = Arc::clone(&started);
    let cancelled = Arc::new(AtomicBool::new(false));
    let cancelled_worker = Arc::clone(&cancelled);
    let mut registry = CommandRegistry::new();
    registry
        .register(CommandSpec::new(
            CommandMetadata::new(id("test.forever"), "长任务", "test"),
            move |_session: &mut Session,
                  _params: &Value,
                  ctx: &CommandContext|
                  -> Result<Option<Value>> {
                started_worker.store(true, Ordering::SeqCst);
                loop {
                    if ctx.is_cancelled() {
                        cancelled_worker.store(true, Ordering::SeqCst);
                        return Err(HgisError::Cancelled);
                    }
                    std::thread::sleep(Duration::from_millis(1));
                }
            },
        ))
        .expect("注册");
    let bus = CommandBus::new(registry);
    let mut session = test_session();
    {
        let _handle = bus
            .execute_async(
                &mut session,
                &id("test.forever"),
                json!({}),
                ExecuteOptions::new(),
            )
            .expect("启动");
        let mut waited = 0;
        while !started.load(Ordering::SeqCst) && waited < 500 {
            std::thread::sleep(Duration::from_millis(1));
            waited += 1;
        }
        assert!(started.load(Ordering::SeqCst), "工作线程应已启动");
    }
    let mut waited = 0;
    while !cancelled.load(Ordering::SeqCst) && waited < 500 {
        std::thread::sleep(Duration::from_millis(1));
        waited += 1;
    }
    assert!(cancelled.load(Ordering::SeqCst), "丢弃句柄应请求取消");
    assert!(session.layers().is_empty());
}

#[test]
fn non_undoable_view_set_does_not_touch_history() {
    let bus = bus();
    let mut session = test_session();
    let mut history = UndoStack::new();
    bus.execute_in_transaction(
        &mut session,
        &mut history,
        &id(builtin_ids::LAYER_ADD),
        json!({"name": "道路"}),
        &ExecuteOptions::new(),
    )
    .expect("添加图层");
    assert_eq!(history.undo_depth(), 1);

    // 连续平移/缩放/旋转：视图更新但不新增历史，也不淘汰已有可撤销记录
    for step in 0..10 {
        bus.execute_in_transaction(
            &mut session,
            &mut history,
            &id(builtin_ids::VIEW_SET),
            json!({
                "center_x": step as f64,
                "center_y": -step as f64,
                "scale": 1.0 + step as f64 * 0.1,
                "rotation": 0.05 * step as f64,
                "viewport_width": 800.0,
                "viewport_height": 600.0,
            }),
            &ExecuteOptions::new(),
        )
        .expect("设置视图");
    }
    assert_eq!(history.undo_depth(), 1, "view.set 不产生撤销记录");
    assert!((session.view().scale - 1.9).abs() < 1e-9);
    assert!((session.view().rotation - 0.45).abs() < 1e-9);

    // 非法 view.set 仍回滚、不改状态、不留历史
    let before = session.clone();
    let err = bus
        .execute_in_transaction(
            &mut session,
            &mut history,
            &id(builtin_ids::VIEW_SET),
            json!({"scale": -1.0}),
            &ExecuteOptions::new(),
        )
        .expect_err("非法缩放");
    assert!(err.to_string().contains("缩放"), "{err}");
    assert_eq!(session, before);
    assert_eq!(history.undo_depth(), 1);

    // 撤销仍回退到添加图层之前
    let outcome = bus
        .undo(&mut session, &mut history)
        .expect("撤销")
        .expect("有记录");
    assert_eq!(outcome.label, "添加图层");
    assert!(session.layers().is_empty());
    assert_eq!(history.undo_depth(), 0);
}

#[test]
fn builtin_open_file_command_adds_layers_sets_crs_and_fits_view_undoable() {
    use std::path::Path;

    let fixtures = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("tests")
        .join("fixtures");
    let bus = bus();
    let mut session = test_session();
    let mut history = UndoStack::new();

    // 视口先同步（view.set 不可撤销，不产生历史）
    bus.execute(
        &mut session,
        &id(builtin_ids::VIEW_SET),
        json!({"viewport_width": 800.0, "viewport_height": 600.0}),
        &ExecuteOptions::new(),
    )
    .expect("设置视口");
    assert_eq!(history.undo_depth(), 0);

    let geojson = fixtures.join("sample.geojson");
    let outcome = bus
        .execute_in_transaction(
            &mut session,
            &mut history,
            &id(builtin_ids::LAYER_OPEN_FILE),
            json!({"path": geojson.to_string_lossy()}),
            &ExecuteOptions::new(),
        )
        .expect("打开 GeoJSON");
    let value = outcome.value.clone().expect("返回值");
    assert_eq!(value["layers"][0]["layer_id"], 1);
    assert_eq!(value["layers"][0]["name"], "sample");
    assert_eq!(value["layers"][0]["feature_count"], 2);
    assert_eq!(value["layers"][0]["crs"], "EPSG:4326");
    assert_eq!(value["crs"], "EPSG:4326");

    assert_eq!(session.layers().len(), 1);
    let layer = &session.layers()[0];
    assert_eq!(layer.name, "sample");
    assert_eq!(
        layer.source.as_deref(),
        Some(geojson.to_string_lossy().as_ref())
    );
    assert_eq!(layer.symbol.as_deref(), Some("point:blue"));
    assert_eq!(session.project().crs.as_deref(), Some("EPSG:4326"));

    // 视图适配到范围中心，并保留视口
    let view = session.view();
    assert!((view.center_x - (116.4 + 121.47) / 2.0).abs() < 1e-6);
    assert!((view.center_y - (39.9 + 31.23) / 2.0).abs() < 1e-6);
    assert!(view.scale > 0.0 && view.scale.is_finite());
    assert_eq!((view.viewport_width, view.viewport_height), (800.0, 600.0));
    let expected_scale: f64 = (800.0_f64 / (5.07 * 1.1)).min(600.0 / (8.67 * 1.1));
    assert!(
        (view.scale - expected_scale).abs() < 1e-6,
        "scale={}",
        view.scale
    );

    // 事件按顺序：图层 → CRS → 视图
    assert!(matches!(outcome.events[0], EngineEvent::LayerAdded { .. }));
    assert_eq!(
        outcome.events[1],
        EngineEvent::ProjectCrsChanged {
            crs: Some("EPSG:4326".to_string())
        }
    );
    assert!(matches!(outcome.events[2], EngineEvent::ViewChanged { .. }));
    assert_eq!(history.undo_depth(), 1);
    assert_eq!(history.undo_label(), Some("打开数据文件"));

    // 撤销：图层、CRS 与视图一起还原
    let undone = bus
        .undo(&mut session, &mut history)
        .expect("撤销")
        .expect("有记录");
    assert_eq!(undone.label, "打开数据文件");
    assert!(session.layers().is_empty());
    assert_eq!(session.project().crs, None);
    assert_eq!(session.view().center_x, 0.0);
    assert_eq!(session.view().scale, 1.0);
    assert_eq!(session.view().viewport_width, 800.0);

    // 重做：再次得到图层与 CRS
    let redone = bus
        .redo(&mut session, &mut history)
        .expect("重做")
        .expect("有记录");
    assert_eq!(redone.label, "打开数据文件");
    assert_eq!(session.layers().len(), 1);
    assert_eq!(session.project().crs.as_deref(), Some("EPSG:4326"));

    // GeoPackage 多图层：全部打开并跳过已设置的 CRS；fit=false 不改视图
    let gpkg = fixtures.join("sample.gpkg");
    let before_view = session.view();
    let outcome = bus
        .execute_in_transaction(
            &mut session,
            &mut history,
            &id(builtin_ids::LAYER_OPEN_FILE),
            json!({"path": gpkg.to_string_lossy(), "fit": false}),
            &ExecuteOptions::new(),
        )
        .expect("打开 GeoPackage");
    assert_eq!(session.layers().len(), 3);
    assert_eq!(session.layers()[1].name, "Cities");
    assert_eq!(
        session.layers()[1].source.as_deref(),
        Some(format!("{}#cities", gpkg.to_string_lossy()).as_str())
    );
    assert_eq!(session.layers()[2].name, "Roads");
    assert_eq!(session.layers()[2].symbol.as_deref(), Some("line:blue"));
    assert_eq!(session.view(), before_view);
    assert_eq!(
        outcome.value.as_ref().unwrap()["layers"]
            .as_array()
            .unwrap()
            .len(),
        2
    );
    assert_eq!(history.undo_depth(), 2);

    // 指定 GeoPackage 图层 + 重命名
    bus.execute_in_transaction(
        &mut session,
        &mut history,
        &id(builtin_ids::LAYER_OPEN_FILE),
        json!({"path": gpkg.to_string_lossy(), "layer": "Roads", "name": "道路网", "fit": false}),
        &ExecuteOptions::new(),
    )
    .expect("打开指定图层");
    assert_eq!(session.layers().len(), 4);
    assert_eq!(session.layers()[3].name, "道路网");

    // 不支持格式：可读错误、状态与历史不变
    let before = session.clone();
    let depth = history.undo_depth();
    let err = bus
        .execute_in_transaction(
            &mut session,
            &mut history,
            &id(builtin_ids::LAYER_OPEN_FILE),
            json!({"path": fixtures.join("sample.cpg").to_string_lossy()}),
            &ExecuteOptions::new(),
        )
        .expect_err("不支持的格式");
    assert!(err.to_string().contains("不支持的文件格式"), "{err}");
    assert_eq!(session, before);
    assert_eq!(history.undo_depth(), depth);

    // 缺失参数与不存在文件
    let err = bus
        .execute_in_transaction(
            &mut session,
            &mut history,
            &id(builtin_ids::LAYER_OPEN_FILE),
            json!({"path": "/no/such/file.shp"}),
            &ExecuteOptions::new(),
        )
        .expect_err("文件不存在");
    assert!(err.to_string().contains("文件不存在"), "{err}");
    assert_eq!(session, before);
}

#[test]
fn progress_math_and_reporter() {
    let progress = Progress::new(1, Some(4)).with_message("步骤");
    assert_eq!(progress.fraction(), Some(0.25));
    assert_eq!(progress.percent(), Some(25.0));
    assert_eq!(Progress::new(1, None).fraction(), None);
    assert_eq!(Progress::new(1, Some(0)).percent(), None);
    assert_eq!(Progress::new(9, Some(4)).percent(), Some(100.0));

    let reporter = ProgressReporter::default();
    assert!(reporter.latest().is_none());
    let seen = Arc::new(Mutex::new(Vec::new()));
    let sink = Arc::clone(&seen);
    let reporter = ProgressReporter::new(Some(Arc::new(move |item| {
        sink.lock().expect("锁").push(item.clone());
    })));
    reporter.report(progress.clone());
    assert_eq!(reporter.latest(), Some(progress));
    assert_eq!(seen.lock().expect("锁").len(), 1);
    reporter.clear();
    assert!(reporter.latest().is_none());
}
