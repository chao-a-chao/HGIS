//! 编辑会话（T2001）。草稿只记录本次编辑的事件，保存成功后才对外可见。
//! 保存建立新检查点，放弃或释放会话只丢弃最后一次保存之后的修改。

use crate::{CommandBus, EngineEvent, HistoryOutcome, LayerEntry, LayerId, Session, UndoStack};
use hgis_core::{HgisError, Result};

/// 数据源回写策略。前三类由存储层在数据库事务中写入。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum WriteTarget {
    GeoPackage,
    PostGis,
    Sqlite,
    /// 其他文件先写临时副本，完成后原子替换。
    AtomicReplace,
}

impl WriteTarget {
    /// 从图层数据源判定回写策略，兼容打开文件时生成的 path#table 引用。
    pub fn from_source(source: &str) -> Result<Self> {
        let source = source.trim().to_ascii_lowercase();
        if source.is_empty() {
            return Err(HgisError::InvalidInput("编辑图层缺少数据源".into()));
        }
        if ["pg:", "postgres:", "postgresql:", "postgis:"]
            .iter()
            .any(|p| source.starts_with(p))
        {
            return Ok(Self::PostGis);
        }
        let path = source
            .split_once('#')
            .map_or(source.as_str(), |(path, _)| path);
        if path.ends_with(".gpkg") {
            Ok(Self::GeoPackage)
        } else if source.starts_with("sqlite:")
            || path.ends_with(".sqlite")
            || path.ends_with(".sqlite3")
            || path.ends_with(".db")
        {
            Ok(Self::Sqlite)
        } else {
            Ok(Self::AtomicReplace)
        }
    }
}

/// 独占主会话和历史栈，使编辑期间没有其他写者能改变保存基线。
pub struct EditSession<'a> {
    session: &'a mut Session,
    history: &'a mut UndoStack,
    bus: &'a CommandBus,
    layer_id: LayerId,
    target: WriteTarget,
    draft: Session,
}

impl<'a> EditSession<'a> {
    /// 开始指定图层的编辑，返回独立草稿。外层事务未结束时禁止独立回写，
    /// 否则外层回滚将无法撤回已经生效的存储变更。
    pub fn begin(
        session: &'a mut Session,
        history: &'a mut UndoStack,
        bus: &'a CommandBus,
        layer_id: LayerId,
    ) -> Result<Self> {
        if history.is_in_transaction() {
            return Err(HgisError::InvalidInput(
                "已有进行中的事务，无法开始编辑".into(),
            ));
        }
        let layer = session
            .layer(layer_id)
            .ok_or_else(|| HgisError::InvalidInput(format!("图层 {layer_id} 不存在")))?;
        let target = WriteTarget::from_source(layer.source.as_deref().unwrap_or_default())?;
        let draft = Session::from_snapshot(&session.snapshot())?;
        Ok(Self {
            session,
            history,
            bus,
            layer_id,
            target,
            draft,
        })
    }

    /// 返回开始编辑时解析的回写策略。
    pub fn target(&self) -> WriteTarget {
        self.target
    }

    /// 返回只读预览，事件日志仅包含尚未保存的操作。
    pub fn preview(&self) -> &Session {
        &self.draft
    }

    /// 比较当前草稿和最近保存状态，抵消的修改不算脏。
    pub fn is_dirty(&self) -> bool {
        self.draft.snapshot() != self.session.snapshot()
    }

    /// 原子应用一条编辑命令产生的有序事件，任一事件失败时保留原草稿。
    pub fn execute(&mut self, events: impl IntoIterator<Item = EngineEvent>) -> Result<()> {
        let mut next = Session::from_snapshot(&self.draft.snapshot())?;
        for event in events {
            // 工程切换或删除目标会使已判定的回写地址失效。
            if matches!(event, EngineEvent::ProjectLoaded { .. })
                || matches!(event, EngineEvent::LayerRemoved { layer_id } if layer_id == self.layer_id)
            {
                return Err(HgisError::InvalidInput(
                    "编辑期间不能替换工程或删除目标图层".into(),
                ));
            }
            next.apply(event)?;
        }
        self.draft.accept_edit(next);
        Ok(())
    }

    /// 将草稿提交到引擎内存，返回单条撤销记录的结果。需要持久化时使用 Self::save_with。
    pub fn save(&mut self) -> Result<Option<HistoryOutcome>> {
        self.save_with(|_, _, _| Ok(()))
    }

    /// 校验后向回写函数一次性交付策略、目标图层和全部增量，成功时返回提交结果，空编辑返回 None。
    /// 调用方负责在同一存储事务内检查行版本并写入，或用临时副本原子替换；
    /// 返回错误须保证存储未变，此时草稿仍可重试，主会话、历史与订阅者均不受影响。
    pub fn save_with(
        &mut self,
        write: impl FnOnce(WriteTarget, &LayerEntry, &[EngineEvent]) -> Result<()>,
    ) -> Result<Option<HistoryOutcome>> {
        let checkpoint = Session::from_snapshot(&self.draft.snapshot())?;
        if !self.is_dirty() {
            self.draft = checkpoint;
            return Ok(None);
        }
        let layer = self
            .session
            .layer(self.layer_id)
            .ok_or_else(|| HgisError::Internal("编辑目标图层丢失".into()))?;
        let outcome = self
            .history
            .commit_edit(self.session.snapshot(), &self.draft, || {
                write(self.target, layer, self.draft.events())
            })?;
        self.session
            .accept_edit(std::mem::replace(&mut self.draft, checkpoint));
        self.bus.publish(&outcome.events);
        Ok(Some(outcome))
    }

    /// 结束编辑并放弃未保存的草稿。主会话从未接收这些事件，无需发布逆事件。
    pub fn discard(self) {}
}

#[cfg(test)]
mod tests;
