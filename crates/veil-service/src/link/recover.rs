//! 仅恢复缺失链接。使用本机路径缓存的身份，禁止覆盖并发写入的入口，发布后重新核对。

use crate::{
    config::{AppConfig, LinkRecord},
    error::{Result, VeilError},
    link::VeilLink,
    storage::invalid,
};
use std::path::Path;
impl AppConfig {
    /// 缓存必须精确命中原路径。查不到时返回原选择器错误，不扫描其他目录。
    pub(crate) fn cached_link(&self, absolute: &Path, input: &str) -> Result<VeilLink> {
        let record: LinkRecord = self
            .store()?
            .record(
                "link_cache",
                absolute.to_str().ok_or_else(|| invalid("链接路径无效"))?,
            )?
            .ok_or_else(|| VeilError::VeilNotFound(input.into()))?;

        Ok(record.link)
    }
    /// 只在调用者已核对容器登记后执行。并发创建同名入口时也必须验证身份。
    pub(crate) fn restore_link(&mut self, absolute: &Path, link: &VeilLink) -> Result<()> {
        // 恢复：把缓存正文重新写到原路径（原位置已被别人占用则不覆盖）。
        match link.save_new(absolute) {
            Ok(()) => {}
            Err(VeilError::Io(error)) if error.kind() == std::io::ErrorKind::AlreadyExists => {}
            Err(error) => return Err(error),
        }
        // 写回后立刻复核该位置的链接属于同一个容器，防止并发占用。
        let observed = self.cache_link(absolute)?;
        if observed.veil.veil_id != link.veil.veil_id {
            return Err(VeilError::VeilIdConflict(
                "链接位置已被另一个入口占用".into(),
            ));
        }

        Ok(())
    }
}
