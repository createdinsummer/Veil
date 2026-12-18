//! 便携链接的 JSONC 格式、身份校验及排他发布。
use crate::error::VeilError;
use chrono::Utc;
use serde::{Deserialize, Serialize};
use std::fs;
use std::path::Path;

/// `.veil-link` 文件扩展名。
pub const LINK_EXTENSION: &str = "veil-link";

/// JSONC 格式的便携定位文件，可复制到其他位置或由本机数据库中的正文缓存重新生成。
///
/// 业务定位：链接文件的完整序列化模型。version 标识格式版本，created_at 记录链接
/// 创建时间，veil 承载容器自身身份。链接不保存文件内容、密码或容器目录位置——
/// 打开容器时仍需通过本机登记按 veil_id 定位实际目录。
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct VeilLink {
    /// 链接文件格式版本。
    pub version: String,
    /// RFC 3339 格式的链接创建时间。
    pub created_at: String,
    /// 容器自身身份信息。
    pub veil: LinkVeil,
}

/// 容器自身身份信息，不包含工作区归属或路径。
///
/// 只有三个字段：稳定 ID、展示名称、容器原始创建时间。veil_id 是跨目录移动、
/// 改名都不变的身份锚点；名称和时间只用于展示与识别，不参与定位。
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct LinkVeil {
    /// 不随路径或展示名称变化的容器稳定 ID。
    pub veil_id: String,
    /// 面向用户的容器名称。
    pub veil_name: String,

    /// RFC 3339 格式的容器原始创建时间，来自解锁后的容器数据库。
    pub created_at: String,
}

impl VeilLink {
    /// 功能：用已知容器身份组装一份链接正文，供后续验证并保存。
    /// 入参：veil_id/veil_name/veil_created_at: impl `Into<String>`，分别为稳定 ID、展示名及容器原始创建时间文本。
    /// 返回值：VeilLink，version 为 1.0，链接自身创建时间取当前 UTC，容器字段原样保存。
    /// 异常：只构造对象，不返回 Result，也不立即验证输入。
    /// 注意事项：不查询容器数据库，不写文件；创建时间文本在后续 validate 只检查非空，不校验完整 RFC 3339 语法。
    pub fn new(
        veil_id: impl Into<String>,
        veil_name: impl Into<String>,
        veil_created_at: impl Into<String>,
    ) -> Self {
        Self {
            version: default_version(),
            created_at: now(),
            veil: LinkVeil {
                veil_id: veil_id.into(),
                veil_name: veil_name.into(),
                created_at: veil_created_at.into(),
            },
        }
    }

    /// 功能：从磁盘链接读取容器选择所需的身份与展示信息，并进行当前格式校验。
    /// 入参：path: &Path 为链接文件路径，不在这里强制要求 veil-link 扩展名。
    /// 返回值：Ok(VeilLink)，正文通过 JSONC 反序列化及 validate 的身份/版本/非空字段检查。
    /// 异常：文件读取含非 UTF-8 失败包装为 ConfigError；JSONC 或字段校验失败为 InvalidFormat。
    /// 注意事项：错误说明可能带路径，应由统一日志入口分类脱敏；读取成功不证明容器已登记、存在或密码正确。
    pub fn load(path: &Path) -> Result<Self, VeilError> {
        // 先把 I/O 错误和格式错误分层，便于调用方决定是修复路径还是修复内容。
        let content = fs::read_to_string(path).map_err(|error| {
            VeilError::ConfigError(format!("读取链接文件失败 {}: {}", path.display(), error))
        })?;

        let link: Self = crate::jsonc::from_str(&content).map_err(|error| {
            VeilError::InvalidFormat(format!("链接文件格式错误 {}: {}", path.display(), error))
        })?;
        link.validate()?;
        Ok(link)
    }

    /// 功能：保存或更新一份链接正文，在合法旧 JSONC 上尽量保留仍存在字段旁的注释。
    /// 入参：self: &VeilLink 为要持久化的完整模型；path: &Path 为目标文件，允许替换已有链接。
    /// 返回值：validate 与 jsonc::save 成功时 Ok(())。
    /// 异常：身份/版本/非空字段非法返回 InvalidFormat；旧文本、序列化或文件写入失败传播 VeilError。
    /// 注意事项：与 save_new 不同，此方法允许更新现有目标；不登记 link_cache，文件与本机缓存同步由上层负责。
    /// 父目录创建和替换由通用原子写入处理，发布后的目录同步失败在该通用路径中仅告警。
    pub fn save(&self, path: &Path) -> Result<(), VeilError> {
        self.validate()?;

        crate::jsonc::save(path, self)
    }

    /// 功能：以禁止覆盖方式发布一份完整新链接，避免把已存在入口替换成其他容器。
    /// 入参：self: &VeilLink 为已准备正文；path: &Path 为尚不存在的最终输出路径。
    /// 返回值：模型校验、父目录准备、临时写入/文件同步、禁止覆盖发布及目录同步成功时 Ok(())。
    /// 异常：非法模型、序列化或 I/O 失败返回 VeilError，目标已存在时为 AlreadyExists 类 I/O 错误。
    /// 注意事项：目标扩展名由上层计划检查，本方法不检查；发布之后父目录同步失败也返回 Err，此时文件可能已经完整存在。
    /// 不自动写本机缓存，也不保证所有平台与硬件故障下的断电持久性。
    pub fn save_new(&self, path: &Path) -> Result<(), VeilError> {
        use std::io::Write;
        self.validate()?;
        let parent = path
            .parent()
            .filter(|p| !p.as_os_str().is_empty())
            .unwrap_or(Path::new("."));
        // 准备父目录并请求同步新建目录项，然后在同目录创建临时文件；持久性仍取决于平台与设备。
        crate::fsutil::create_dir_all_durable(parent)?;
        let mut temp = tempfile::NamedTempFile::new_in(parent)?;
        // 新建正文使用带缩进的标准 JSON，属于 JSONC 子集；与更新保存不同，这里没有旧注释需要保留。
        temp.write_all(
            &serde_json::to_vec_pretty(self)
                .map_err(|e| VeilError::SerializationError(e.to_string()))?,
        )?;
        // 先落盘再改名：保证新链接要么完整存在、要么完全不存在，不会出现半截文件。
        temp.as_file().sync_all()?;
        temp.persist_noclobber(path)
            .map_err(|e| VeilError::Io(e.error))?;
        // 发布后请求同步父目录；失败会报错，但不能安全撤销已经创建的最终路径。
        crate::fsutil::sync_directory(parent)?;
        Ok(())
    }

    /// 功能：取出链接记录的容器展示名称，供界面或命令显示。
    /// 入参：self: &VeilLink。
    /// 返回值：String，为 veil.veil_name 的独立副本。
    /// 异常：只复制内存文本，不返回错误。
    /// 注意事项：是链接中保存的名称，可能落后于容器当前权威名称，不触发解锁或刷新。
    pub fn veil_name(&self) -> String {
        self.veil.veil_name.clone()
    }

    /// 功能：拒绝缺少必要身份和展示信息的链接，供读取与两种保存入口共同使用。
    /// 入参：self: &VeilLink，检查 veil_id、version、链接创建时间、名称及容器创建时间。
    /// 返回值：ID 能作为安全单目录段、version 精确为 1.0，其他必需文本 trim 后非空时 Ok(())。
    /// 异常：ID 规则、版本或必需字段不符合时返回 InvalidFormat。
    /// 注意事项：不验证时间戳语法、不要求 ID 具备固定 veil-随机格式，不核对实际容器或本机登记，也不校验文件位置。
    pub(crate) fn validate(&self) -> Result<(), VeilError> {
        crate::work::validate_veil_id(&self.veil.veil_id)?;
        if self.version != default_version() || self.created_at.trim().is_empty() {
            return Err(VeilError::InvalidFormat(
                "链接版本无效或缺少创建时间".to_string(),
            ));
        }
        if self.veil.veil_name.trim().is_empty() || self.veil.created_at.trim().is_empty() {
            return Err(VeilError::InvalidFormat(
                "链接缺少容器名称或创建时间".to_string(),
            ));
        }
        Ok(())
    }
}

/// 功能：为新链接记录生成当前创建时间文本。
/// 入参：无，读取 UTC 系统时钟。
/// 返回值：String，Chrono 输出的 RFC 3339 文本。
/// 异常：不返回业务错误。
/// 注意事项：是可调整系统时钟的观察值，不用于测量时长，也不是容器原始创建时间。
fn now() -> String {
    Utc::now().to_rfc3339()
}

/// 功能：集中提供当前链接正文格式标识，供构造与校验一致使用。
/// 入参：无。
/// 返回值：String，固定为 1.0。
/// 异常：不返回错误。
/// 注意事项：这是链接格式版本，不是应用包版本或 .veil 便携包的版本 2。
fn default_version() -> String {
    "1.0".to_string()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    /// 验证链接缓存只保存稳定容器身份信息，并在 JSONC 更新时保留用户注释。
    /// 入参：无；由 Rust 测试运行器调用，场景数据在测试体内准备。
    /// 返回值：无；正常执行至末尾表示本场景通过。
    /// 异常：测试准备、业务调用或断言中的 panic 会使测试失败，不作为生产错误返回。
    /// 注意事项：本方法仅验证注释所述场景；涉及的环境和资源按测试体中的方式初始化与清理。
    fn link_contains_only_identity_and_preserves_comments() {
        let dir = tempfile::TempDir::new().unwrap();
        let path = dir.path().join("photos.veil-link");
        let mut link = VeilLink::new("veil-1234", "photos", "2020-01-02T03:04:05Z");
        link.save(&path).unwrap();
        let content = fs::read_to_string(&path).unwrap().replace(
            "\"veil_name\": \"photos\",",
            "/* 展示名称 */ \"veil_name\": \"photos\", // 名称说明",
        );
        fs::write(&path, content).unwrap();
        link.veil.veil_name = "new-photos".into();
        link.save(&path).unwrap();
        let content = fs::read_to_string(&path).unwrap();
        assert!(content.contains("/* 展示名称 */"));
        assert!(content.contains("// 名称说明"));
        let loaded = VeilLink::load(&path).unwrap();
        assert_eq!(loaded.veil.veil_name, "new-photos");
        assert_eq!(loaded.veil.created_at, "2020-01-02T03:04:05Z");
        let document = serde_json::to_value(loaded).unwrap();
        assert_eq!(document.as_object().unwrap().len(), 3);
        assert_eq!(document["veil"].as_object().unwrap().len(), 3);
    }

    #[test]
    /// 验证身份字段无效时不写入或覆盖已有链接文件。
    /// 入参：无；由 Rust 测试运行器调用，场景数据在测试体内准备。
    /// 返回值：无；正常执行至末尾表示本场景通过。
    /// 异常：测试准备、业务调用或断言中的 panic 会使测试失败，不作为生产错误返回。
    /// 注意事项：本方法仅验证注释所述场景；涉及的环境和资源按测试体中的方式初始化与清理。
    fn invalid_identity_is_never_saved() {
        let dir = tempfile::TempDir::new().unwrap();
        let path = dir.path().join("invalid.veil-link");
        for id in ["", "../outside", "a/b", "a\\b", "."] {
            assert!(
                VeilLink::new(id, "photos", "2020-01-02T03:04:05Z")
                    .save(&path)
                    .is_err()
            );
            assert!(!path.exists());
        }
    }
}
