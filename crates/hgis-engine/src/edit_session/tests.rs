use super::*;
use crate::{CommandRegistry, LayerEntry, Project};
use std::sync::{Arc, Mutex};

/// 创建带已有日志、指定数据源的单图层会话。
fn fixture(source: &str) -> Result<Session> {
    let mut session = Session::new(Project::new("编辑")?)?;
    session.push_layer(LayerEntry::new(1, "道路")?.with_source(source))?;
    Ok(session)
}

/// 构造指定图层的可见性事件，供批量编辑和失败路径复用。
fn visibility(layer_id: LayerId, visible: bool) -> EngineEvent {
    EngineEvent::VisibilityChanged { layer_id, visible }
}

/// 多步编辑仅保存一次，原日志保留，订阅顺序与撤销重做一致。
#[test]
fn save_one_transaction_and_publish_once() -> Result<()> {
    let mut session = fixture("roads.gpkg#roads")?;
    let before = session.snapshot();
    let mut history = UndoStack::new();
    let bus = CommandBus::new(CommandRegistry::new());
    let log = Arc::new(Mutex::new(Vec::new()));
    let sink = log.clone();
    bus.subscribe(Arc::new(move |e| sink.lock().unwrap().push(e.clone())));
    let mut edit = EditSession::begin(&mut session, &mut history, &bus, 1)?;
    assert!(!edit.is_dirty());
    edit.execute([visibility(1, false)])?;
    assert!(edit.is_dirty());
    edit.execute([EngineEvent::ProjectCrsChanged {
        crs: Some("EPSG:4326".into()),
    }])?;
    assert!(log.lock().unwrap().is_empty());
    let after = edit.preview().snapshot();
    let outcome = edit.save()?.unwrap();
    assert_eq!(history.undo_depth(), 1);
    assert_eq!(session.snapshot(), after);
    assert_eq!(&session.events()[1..], outcome.events);
    assert_eq!(*log.lock().unwrap(), outcome.events);
    bus.undo(&mut session, &mut history)?;
    assert_eq!(session.snapshot(), before);
    bus.redo(&mut session, &mut history)?;
    assert_eq!(session.snapshot(), after);
    assert_eq!(*log.lock().unwrap(), session.events()[1..]);
    Ok(())
}

/// 放弃和直接释放均不触碰选择、图层编号、日志及已有重做分支。
#[test]
fn discard_preserves_original_and_redo() -> Result<()> {
    let mut session = fixture("a.shp")?;
    session.select_features(1, vec![7])?;
    let mut history = UndoStack::new();
    history.begin(&session, "隐藏")?;
    session.set_visibility(1, false)?;
    history.commit(&mut session)?;
    history.undo(&mut session)?;
    let before = session.clone();
    let bus = CommandBus::new(CommandRegistry::new());
    bus.subscribe(Arc::new(|_| panic!("放弃不应发布")));
    for explicit in [true, false] {
        let mut edit = EditSession::begin(&mut session, &mut history, &bus, 1)?;
        edit.execute([
            EngineEvent::LayerAdded {
                layer: LayerEntry::new(2, "临时")?,
                index: 0,
            },
            EngineEvent::SelectionChanged {
                active_layer: None,
                selected: Default::default(),
            },
        ])?;
        if explicit {
            edit.discard();
        }
        assert_eq!(session, before);
        assert_eq!(history.redo_depth(), 1);
        assert!(!history.is_in_transaction());
    }
    Ok(())
}

/// 批内错误不留下部分变更，写入冲突不污染历史和总线，允许重试。
#[test]
fn failure_is_atomic_and_retryable() -> Result<()> {
    let mut session = fixture("a.geojson")?;
    let mut history = UndoStack::new();
    let bus = CommandBus::new(CommandRegistry::new());
    let mut edit = EditSession::begin(&mut session, &mut history, &bus, 1)?;
    assert!(
        edit.execute([visibility(1, false), visibility(9, true)])
            .is_err()
    );
    assert!(!edit.is_dirty());
    edit.execute([visibility(1, false)])?;
    assert!(
        edit.save_with(|target, _, events| {
            assert_eq!(target, WriteTarget::AtomicReplace);
            assert_eq!(events, [visibility(1, false)]);
            Err(HgisError::InvalidInput("行版本冲突".into()))
        })
        .is_err()
    );
    assert!(edit.is_dirty());
    edit.save_with(|_, _, _| Ok(()))?;
    assert!(!edit.is_dirty());
    assert_eq!(history.undo_depth(), 1);
    assert_eq!(session.events().len(), 2);
    Ok(())
}

/// 空操作和抵消的修改不应触发回写或占用历史。
#[test]
fn net_zero_is_clean() -> Result<()> {
    let mut session = fixture("a.json")?;
    let mut history = UndoStack::new();
    let bus = CommandBus::new(CommandRegistry::new());
    let mut edit = EditSession::begin(&mut session, &mut history, &bus, 1)?;
    edit.execute([visibility(1, false), visibility(1, true)])?;
    assert!(!edit.is_dirty());
    assert!(
        edit.save_with(|_, _, _| panic!("空提交"))
            .unwrap()
            .is_none()
    );
    edit.discard();
    assert_eq!(history.undo_depth(), 0);
    assert_eq!(session.events().len(), 1);
    Ok(())
}

/// 无效目标及嵌套保存不能绕过外层事务。
#[test]
fn reject_invalid_start() -> Result<()> {
    let mut session = fixture("a.shp")?;
    let missing = session.add_layer("无源")?;
    let mut history = UndoStack::new();
    let bus = CommandBus::new(CommandRegistry::new());
    for id in [missing, 99] {
        assert!(EditSession::begin(&mut session, &mut history, &bus, id).is_err());
    }
    history.begin(&session, "外层")?;
    assert!(EditSession::begin(&mut session, &mut history, &bus, 1).is_err());
    assert_eq!(history.open_depth(), 1);
    Ok(())
}

/// 数据库表走事务，普通文件使用临时副本原子替换。
#[test]
fn write_targets() {
    for (source, target) in [
        ("a.GPKG#roads", WriteTarget::GeoPackage),
        ("a.sqlite3#roads", WriteTarget::Sqlite),
        ("a.sqlite", WriteTarget::Sqlite),
        ("PG:dbname=gis", WriteTarget::PostGis),
        ("postgresql://localhost/db", WriteTarget::PostGis),
        ("a.shp", WriteTarget::AtomicReplace),
        ("a.geojson", WriteTarget::AtomicReplace),
    ] {
        assert_eq!(WriteTarget::from_source(source).unwrap(), target);
    }
    assert!(WriteTarget::from_source(" ").is_err());
}

/// 每次保存只回写当前增量，并携带真实表引用，放弃保留最近保存点。
#[test]
fn discard_after_two_saves() -> Result<()> {
    let mut session = fixture("data.gpkg#roads")?;
    let mut history = UndoStack::new();
    let bus = CommandBus::new(CommandRegistry::new());
    let mut edit = EditSession::begin(&mut session, &mut history, &bus, 1)?;
    for visible in [false, true] {
        edit.execute([visibility(1, visible)])?;
        edit.save_with(|target, layer, events| {
            assert_eq!(target, WriteTarget::GeoPackage);
            assert_eq!(layer.source.as_deref(), Some("data.gpkg#roads"));
            assert_eq!(events, [visibility(1, visible)]);
            Ok(())
        })?;
        assert!(edit.preview().events().is_empty());
    }
    edit.execute([visibility(1, false)])?;
    edit.discard();
    assert_eq!(history.undo_depth(), 2);
    assert!(session.layers()[0].visible);
    assert_eq!(session.events().len(), 3);
    Ok(())
}

/// 保存失败后放弃，不得提前通知或清空原重做分支。
#[test]
fn failed_write_keeps_redo_and_log() -> Result<()> {
    let mut session = fixture("a.sqlite#roads")?;
    let mut history = UndoStack::new();
    history.begin(&session, "隐藏")?;
    session.set_visibility(1, false)?;
    history.commit(&mut session)?;
    history.undo(&mut session)?;
    let before = session.clone();
    let bus = CommandBus::new(CommandRegistry::new());
    bus.subscribe(Arc::new(|_| panic!("失败不能发布事件")));
    let mut edit = EditSession::begin(&mut session, &mut history, &bus, 1)?;
    assert!(
        edit.execute([EngineEvent::LayerRemoved { layer_id: 1 }])
            .is_err()
    );
    edit.execute([visibility(1, false)])?;
    assert!(
        edit.save_with(|_, _, _| Err(HgisError::InvalidInput("写入失败".into())))
            .is_err()
    );
    edit.discard();
    assert_eq!(session, before);
    assert_eq!(history.redo_depth(), 1);
    assert_eq!(history.undo_depth(), 0);
    Ok(())
}
