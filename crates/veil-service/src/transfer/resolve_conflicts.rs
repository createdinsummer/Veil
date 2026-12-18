//! 按方向提交冲突决议。队列在同一把锁内核对批次、目标和完整性后才放行。

use super::queue::ConflictQueue;
use crate::{ServiceError, VeilService, storage::invalid};
use veil_protocol::{Direction, SessionImportAction, SessionImportResolution};

/// 旧令牌、遗漏项、重复项及任务已结束均拒绝。失败不会部分应用本批选择。
pub fn execute(
    service: &VeilService,
    direction: Direction,
    id: &str,
    resolutions: Vec<SessionImportResolution>,
) -> Result<(), ServiceError> {
    match direction {
        Direction::Import => service.run("ResolveSessionImportConflicts", || {
            let control = service
                .imports
                .lock()
                .map_err(|_| ServiceError::StateUnavailable)?
                .clone()
                .ok_or(ServiceError::InvalidInput("导入任务已结束"))?;
            control.resolve(id, resolutions)?;
            Ok(())
        }),
        Direction::Export => service.run("ResolveSessionExportConflicts", || {
            let control = service
                .exports
                .lock()
                .map_err(|_| ServiceError::StateUnavailable)?
                .clone()
                .ok_or(ServiceError::InvalidInput("导出任务已结束"))?;
            control.resolve(id, resolutions)?;
            Ok(())
        }),
    }
}

impl<W> ConflictQueue<W> {
    /// 功能：校验用户对当前全部冲突的选择，再把对应挂起工作转入已决队列供流水线继续。
    /// 入参：self: &`ConflictQueue<W>`；id: &str 为当前展示批次令牌；resolutions: `Vec<SessionImportResolution>` 为每个目标的 Skip/Overwrite 选择，取得列表所有权。
    /// 返回值：全部选择合法并入已决队列后 Ok(())。
    /// 异常：状态锁中毒、令牌过期、目标不在批次、重复/漏选、目录或附带错误项选择覆盖、已决队列发送失败均返回 InvalidFormat。
    /// 注意事项：校验完成前保留展示批次；后续真正发送若失败，展示态已被取走，不自动还原或重投工作。
    /// 目标以完整字符串作键，同一批次任务应有互异目标；本方法不取消整传输，也不代替提交时的版本/资源再验证。
    pub fn resolve(
        &self,
        id: &str,
        resolutions: Vec<SessionImportResolution>,
    ) -> crate::error::Result<()> {
        let mut state = self.0.lock().map_err(|_| invalid("传输选择状态不可用"))?;
        // 令牌必须匹配当前展示中的批次，否则视为过期选择。
        let (_, tasks) = state
            .displayed
            .as_ref()
            .filter(|(token, _)| token == id)
            .ok_or_else(|| invalid("这批传输选择已失效"))?;
        // 把用户选择按目标路径建表；目标不重复、且必须都在本批次内。
        // choices 的键为本批目标完整字符串，值为该目标唯一动作；用它同时排除重复回答和检测漏选。
        let mut choices = std::collections::HashMap::new();
        for resolution in resolutions {
            if !tasks
                .iter()
                .any(|task| task.view.target == resolution.target)
                || choices
                    .insert(resolution.target, resolution.action)
                    .is_some()
            {
                return Err(invalid("传输选择无效"));
            }
        }
        // 必须给本批次每条冲突都做出选择，不允许漏选。
        if choices.len() != tasks.len() {
            return Err(invalid("请处理当前批次的全部冲突"));
        }
        // 「覆盖」只允许用于普通文件且无错误：目录与出错项只能跳过/取消。
        for task in tasks {
            if matches!(
                choices.get(&task.view.target),
                Some(SessionImportAction::Overwrite)
            ) && (task.view.is_directory || task.view.error.is_some())
            {
                return Err(invalid("无法覆盖该目标，请跳过或取消"));
            }
        }
        // 校验全部通过：批次出列，把选择写回每个任务。
        let (_, tasks) = state.displayed.take().unwrap();
        let tasks = tasks
            .into_iter()
            .map(|mut task| {
                task.action = choices.remove(&task.view.target);
                task
            })
            .collect();
        // 转入已解决队列，等待流水线重新核对并继续；此时展示态已取走，若内部发送异常不会把原批次恢复回来。
        state
            .resolved
            .try_send_batch(tasks)
            .map_err(|_| invalid("已选择任务队列超出容量"))?;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::transfer::queue::{ConflictView, Waiting};
    use SessionImportAction::{Overwrite, Skip};

    #[test]
    fn invalid_decisions_preserve_the_entire_displayed_batch() {
        let queue = ConflictQueue::default();
        for target in ["file", "dir", "error"] {
            queue
                .push(Waiting {
                    work: (),
                    view: ConflictView {
                        target: target.into(),
                        is_directory: target == "dir",
                        error: (target == "error").then(|| "不可读".into()),
                        same_content: false,
                    },
                    action: None,
                })
                .unwrap();
        }
        let id = queue.poll(3).unwrap().id;
        let choice = |target: &str, action| SessionImportResolution {
            target: target.into(),
            action,
        };
        let valid = || {
            vec![
                choice("dir", Skip),
                choice("file", Overwrite),
                choice("error", Skip),
            ]
        };
        assert!(queue.resolve("expired", valid()).is_err());
        for choices in [
            vec![choice("file", Skip)],
            vec![
                choice("file", Skip),
                choice("file", Skip),
                choice("error", Skip),
            ],
            vec![
                choice("other", Skip),
                choice("dir", Skip),
                choice("error", Skip),
            ],
            vec![
                choice("file", Skip),
                choice("dir", Overwrite),
                choice("error", Skip),
            ],
            vec![
                choice("file", Skip),
                choice("dir", Skip),
                choice("error", Overwrite),
            ],
        ] {
            assert!(queue.resolve(&id, choices).is_err());
            assert!(queue.take_resolved().is_empty());
            let batch = queue.poll(3).unwrap();
            assert_eq!(batch.id, id);
            assert_eq!(batch.conflicts.len(), 3);
        }
        queue.resolve(&id, valid()).unwrap();
        assert!(queue.resolve(&id, valid()).is_err());
        assert!(queue.poll(3).is_none());
        let tasks = queue.take_resolved();
        assert_eq!(tasks.len(), 3);
        assert!(matches!(tasks[0].action, Some(Overwrite)));
        assert!(matches!(tasks[1].action, Some(Skip)));
        assert!(matches!(tasks[2].action, Some(Skip)));
    }
}
