//! 根据链接正文或本机缓存定位已登记容器。身份与实际目录由容器定位规则核对。

use crate::{
    config::{AppConfig, ResolvedVeil},
    error::Result,
    storage::invalid,
};
use std::path::{Path, PathBuf};
impl AppConfig {
    /// 先取得链接身份，再按登记定位；文件缺失时，确认容器存在后才能恢复入口。
    pub(crate) fn resolve_link(&mut self, path: &Path, input: &str) -> Result<ResolvedVeil> {
        let absolute = crate::storage::canonical_path(path)?;
        let recovered = !path.exists();
        let link = if recovered {
            self.cached_link(&absolute, input)?
        } else {
            self.cache_link(path)?
        };
        let mut resolved = self.find_container(&link.veil.veil_id)?;
        if recovered {
            self.restore_link(&absolute, &link)?;
        }

        resolved.link_path = Some(absolute);
        resolved.recovered_link = recovered;

        Ok(resolved)
    }
    /// 功能：为创建链接的调用方沿用统一容器选择器解析与恢复规则。
    /// 入参：self: &mut AppConfig；input: &str 为 ID、名称、现有目录或 veil-link 路径。
    /// 返回值：resolve_veil 成功的 ResolvedVeil，含容器位置和可选链接恢复信息。
    /// 异常：原样传播 resolve_veil 的格式、定位、缓存和文件系统错误。
    /// 注意事项：是兼容转发，不增加额外校验；解析可能写链接文件或缓存，不应当成只读字符串转换。
    pub fn resolve_link_target(&mut self, input: &str) -> Result<ResolvedVeil> {
        self.resolve_veil(input)
    }

    /// 功能：从一个链接入口获得其当前登记容器目录，沿用链接缓存恢复逻辑。
    /// 入参：self: &mut AppConfig；path: &Path 为要交给统一选择器的入口路径，须可转为 UTF-8。
    /// 返回值：Ok(PathBuf)，为 resolve_veil 结果的 veil_dir。
    /// 异常：路径无法转字符串、选择器解析、缓存恢复或容器定位失败传播 VeilError。
    /// 注意事项：方法名并不强制路径扩展名，实际仍按 resolve_veil 规则分支；可能写回缺失链接或刷新缓存。
    pub fn resolve_link_veil_dir(&mut self, path: &Path) -> Result<PathBuf> {
        Ok(self
            .resolve_veil(path.to_str().ok_or_else(|| invalid("路径无效"))?)?
            .veil_dir)
    }
}
