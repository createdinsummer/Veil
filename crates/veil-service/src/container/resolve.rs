//! 按标识、名称、实际目录或链接定位。检查登记不会替换当前计划，prepare 成功才签发可复用句柄。

use crate::config::{AppConfig, ResolvedVeil};
use crate::veil_ops::VeilManager;
use crate::{ServiceError, VeilService};
use crate::{error::Result, link::LINK_EXTENSION, session::Plan, storage::invalid};
use std::path::Path;
use veil_core::error::VeilError;
use veil_protocol::command::ContainerView;

/// 返回本机解析结果，网络调用只确认成功，不导出本地缓存正文。
pub fn execute(
    service: &VeilService,
    selector: &str,
) -> std::result::Result<ResolvedVeil, ServiceError> {
    service.run("ResolveContainer", || {
        Ok(AppConfig::load()?.resolve_veil(selector)?)
    })
}

/// 为终端保存定位结果，未要求输入密码。准备失败保留旧句柄。
pub fn prepare(
    service: &VeilService,
    selector: &str,
) -> std::result::Result<ContainerView, ServiceError> {
    service.run("PrepareContainer", || {
        let handle = prepare_container(selector)?;
        let id = crate::storage::id();
        let data = ContainerView {
            id: id.clone(),
            name: handle.name().into(),
            directory: handle.directory().into(),
            recovered_link: handle.recovered_link().map(Into::into),
        };
        service.remember(id, Plan::Container(handle), data)
    })
}

/// 已定位且绑定容器身份的操作目标。
///
/// 业务定位：解析成功后容器的事实集合（ID/名称/目录/链接）的只读句柄，
/// 可廉价 Clone 并在多个请求间传递；所有底层操作都通过它派生出 VeilManager。
#[derive(Clone)]
pub struct ContainerHandle {
    /// 解析结果：容器 ID、展示名、实际目录、链接路径与恢复标志。
    pub(crate) resolved: ResolvedVeil,
}

impl ContainerHandle {
    /// 读取定位时缓存的容器展示名称。
    /// 入参：self（&ContainerHandle）为已定位句柄。
    /// 返回值：与句柄同寿命的 &str。
    /// 异常：无错误返回。
    /// 注意事项：此处不解锁核对权威名称，名称可能在定位后变化。
    pub fn name(&self) -> &str {
        &self.resolved.veil_name
    }
    /// 借用后续操作绑定的稳定容器身份。
    /// 入参：self（&ContainerHandle）为已定位句柄。
    /// 返回值：&str，定位结果中的容器 ID。
    /// 异常：无错误返回。
    /// 注意事项：不在本方法重新校验；manager 用此身份检查后续开库结果。
    pub(crate) fn id(&self) -> &str {
        &self.resolved.veil_id
    }
    /// 借用加密数据库与密文所在目录。
    /// 入参：self 为已定位句柄。
    /// 返回值：&Path，定位时得到的容器目录。
    /// 异常：无错误返回。
    /// 注意事项：不检查目录现在是否存在；符号链接和挂载状态可能在定位后改变。
    pub fn directory(&self) -> &Path {
        &self.resolved.veil_dir
    }
    /// 向客户端提供定位时采用缓存恢复分支的链接提示。
    /// 入参：self（&ContainerHandle）为定位句柄。
    /// 返回值：恢复标志为 true 且带链接时返回 Some(&Path)，其他情况为 None。
    /// 异常：无错误返回。
    /// 注意事项：标志代表采用缓存恢复路径，不保证本次调用实际新建了文件，也不重新验证文件仍在。
    pub fn recovered_link(&self) -> Option<&Path> {
        if self.resolved.recovered_link {
            self.resolved.link_path.as_deref()
        } else {
            None
        }
    }
    /// 为本次操作生成绑定预期身份的容器管理器。
    /// 入参：self（&ContainerHandle）提供目录和容器 ID。
    /// 返回值：新的 VeilManager，后续开库按预期 ID 核对。
    /// 异常：无错误返回。
    /// 注意事项：仅构造，不开库、不校验密码或申请资源租约；各操作自行完成前置条件。
    pub(crate) fn manager(&self) -> VeilManager {
        VeilManager::for_veil(self.resolved.veil_dir.clone(), &self.resolved.veil_id)
    }
}

/// 按容器选择器解析本机位置，生成可跨请求携带的操作目标。
/// 入参：selector（&str）为 ID、名称、目录或 .veil-link 路径，由 AppConfig 规则解析。
/// 返回值：成功返回 ContainerHandle，含身份、路径和链接恢复提示。
/// 异常：配置/选择器/登记/链接/文件系统失败返回 VeilError。
/// 注意事项：配置加载可能初始化应用库和默认空间；解析链接可能恢复文件或更新缓存，不能称为纯只读，也未必验证容器密码。
pub(crate) fn prepare_container(selector: &str) -> std::result::Result<ContainerHandle, VeilError> {
    let mut config = AppConfig::load()?;
    Ok(ContainerHandle {
        resolved: config.resolve_veil(selector)?,
    })
}

impl AppConfig {
    /// 功能：用本机登记唯一定位容器，并拒绝不可访问空间或同 ID 多副本，保护后续操作不指向错误位置。
    /// 入参：self: &AppConfig；input: &str，与每条登记的 div_id 或 cached_name 精确比较。
    /// 返回值：唯一匹配时 Ok(ResolvedVeil)，link_path=None、recovered_link=false，目录由空间根加容器 ID 得到。
    /// 异常：匹配零条为 VeilNotFound、多条为 VeilNameAmbiguous；空间引用非法、未绑定/库文件缺失、重复实际副本或数据库/I/O 错误也会失败。
    /// 注意事项：不优先 ID 匹配，不读取加密库核验内容；遇到不可用匹配会直接返回，不等收集完全部重名项。
    /// 检查分多次读取且不持长事务；缺库时尽力写 observe_unavailable，写观察失败不会替代原不可用结果。
    pub(crate) fn find_container(&self, input: &str) -> Result<ResolvedVeil> {
        let store = self.store()?;
        let spaces = store.spaces()?;
        // 收集所有匹配（按 ID 或缓存名）的登记。
        // matches 暂存全部可成功定位的匹配入口；每项对应一个容器登记，用数量判断唯一性，
        // 并不按 ID 精确匹配优先于同名匹配排序。
        let mut matches = Vec::new();
        // 遍历登记：每条代表一个本机已知容器入口。
        for r in store.registrations()? {
            if r.div_id != input && r.cached_name != input {
                continue;
            }
            let space = spaces
                .iter()
                .find(|s| s.id == r.space_id)
                .ok_or_else(|| invalid("空间引用无效"))?;
            // 空间未绑定本机目录时无法定位容器文件。
            let root = space
                .local_path
                .as_ref()
                .ok_or_else(|| VeilError::VolumeUnavailable("空间尚未绑定目录".into()))?;
            let directory = root.join(&r.div_id);
            // 容器数据库文件不存在：目录当前不可用（如移动硬盘未挂载），
            // 顺手把观察状态写回，供界面提示而不是误判为已删除。
            if !directory.join(veil_core::database::CONTAINER_DB).is_file() {
                let _ = store.observe_unavailable(&r.div_id);
                return Err(VeilError::VolumeUnavailable("容器目录当前不可用".into()));
            }
            // 复查所有空间下的同名目录：任何其他位置出现同 ID 实际副本都拒绝。
            for s in &spaces {
                if let Some(other) = &s.local_path {
                    let candidate = other.join(&r.div_id);
                    if candidate.is_dir()
                        && std::fs::canonicalize(candidate)? != std::fs::canonicalize(&directory)?
                    {
                        return Err(VeilError::VeilIdConflict("同 ID 存在多个实际副本".into()));
                    }
                }
            }
            matches.push(ResolvedVeil {
                veil_id: r.div_id,
                veil_name: r.cached_name,
                veil_dir: directory,
                link_path: None,
                recovered_link: false,
            });
        }
        // 名称匹配到多个容器：要求用户用 ID 或目录消除歧义。
        if matches.len() > 1 {
            return Err(VeilError::VeilNameAmbiguous(input.into()));
        }
        matches
            .pop()
            .ok_or_else(|| VeilError::VeilNotFound(input.into()))
    }
    /// 功能：核对用户给定目录是否就是本机登记的同一容器位置，避免目录漂移或副本混淆。
    /// 入参：self: &AppConfig；path: &Path 为现有目录路径，会解析符号链接并规范化。
    /// 返回值：目录名查到的唯一登记与实际路径相同后返回 Ok(ResolvedVeil)。
    /// 异常：路径不可解析、目录名非 UTF-8、登记查找失败或路径不一致时返回相应 VeilError。
    /// 注意事项：依赖已有本机登记，不会自动将陌生容器导入登记；不解密或验证 veil.db 内身份。
    pub fn resolve_directory(&self, path: &Path) -> Result<ResolvedVeil> {
        let path = std::fs::canonicalize(path)?;
        // 目录名即容器稳定 ID。
        let identity = path
            .file_name()
            .and_then(|p| p.to_str())
            .ok_or_else(|| invalid("目录名称无效"))?;
        let resolved = self.find_container(identity)?;
        // 登记目录与实际目录不一致时拒绝：避免把新副本当成已登记容器打开。
        if std::fs::canonicalize(&resolved.veil_dir)? != path {
            return Err(VeilError::VeilIdConflict(
                "登记目录与实际目录不一致，请先解锁登记".into(),
            ));
        }
        Ok(resolved)
    }
    /// 功能：统一解释链接、目录或 ID/名称选择器，必要时依据本机缓存恢复丢失链接。
    /// 入参：self: &mut AppConfig；input: &str 为用户选择文本，扩展名精确为 veil-link 时按链接解释，现有目录次之，其余按 ID/名称查找。
    /// 返回值：Ok(ResolvedVeil)，链接分支附绝对 link_path；走缓存恢复分支时 recovered_link=true。
    /// 异常：路径/链接内容、缓存、容器定位或链接创建失败传播 VeilError；恢复位置被另一容器链接占用为 VeilIdConflict。
    /// 注意事项：解析会刷新链接缓存或写回缺失链接，不是纯查找；恢复使用禁止覆盖写入，若被并发占用仍重新读链接并比对 ID。
    /// recovered_link 表示使用缓存恢复路径，即使并发写者已生成同 ID 链接也可能为 true，不证明一定由本次创建文件。
    pub fn resolve_veil(&mut self, input: &str) -> Result<ResolvedVeil> {
        let path = Path::new(input);
        // 分支 1：输入是 .veil-link 文件路径。
        if path.extension().and_then(|p| p.to_str()) == Some(LINK_EXTENSION) {
            return self.resolve_link(path, input);
        }
        // 分支 2：输入是实际存在的目录。
        if path.is_dir() {
            return self.resolve_directory(path);
        }
        // 分支 3：按 ID 或展示名查登记。
        self.find_container(input)
    }
}
