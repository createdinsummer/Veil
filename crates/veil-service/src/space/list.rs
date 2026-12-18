//! 读取空间列表。创建、删除与设置摘要共用下方快照查询，不重新进入请求流程。

use crate::{ServiceError, VeilService};
use crate::{error::VeilError, storage::app::AppStore};
use serde::Serialize;

/// 空间在客户端界面上的展示视图。
///
/// 业务定位：把 app.db 里 space_info 的记录 + 该空间下的容器登记
/// 组装成界面可直接渲染的快照；只用于展示，不修改任何权威数据。
#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub struct SpaceView {
    /// 空间稳定 ID（改名/移动目录都不变）。
    pub id: String,
    /// 空间展示名称。
    pub name: String,
    /// 本机绑定的空间目录路径（未绑定为空字符串）。
    pub path: String,
    /// 是否为系统设置里默认空间的引用对象。
    pub is_default: bool,
    /// 绑定路径当前是否为目录；未绑定或缺失为 false，不代表读写权限已测试。
    pub is_available: bool,
    /// 该空间下已登记容器的摘要列表；空间不可用时为空。
    pub containers: Vec<ContainerSummary>,
}

/// 空间内单个已登记容器的展示摘要。
///
/// 业务定位：未解锁时也要能让界面列出容器，所以这里只放
/// 本机缓存的身份与名称，不代表已验证容器内容。
#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ContainerSummary {
    /// 容器稳定 ID（对应容器库 veil.db 里的 veil_id）。
    pub id: String,
    /// 本机登记缓存的容器展示名称。
    pub name: String,
    /// 按空间目录 + 容器 ID 拼出的容器目录路径。
    pub path: String,
}

/// 返回当前本机登记和目录可用性，数据库错误向调用方传播。
pub fn execute(service: &VeilService) -> Result<Vec<SpaceView>, ServiceError> {
    service.run("ListSpaces", || Ok(list_spaces()?))
}

/// 组装本机空间及容器登记的展示列表，供客户端在未解锁时展示。
/// 入参：无。
/// 返回值：`Vec<SpaceView>`，每项一个空间；仅空间目录当前存在时填入其容器摘要。
/// 异常：应用库打开、默认空间初始化或查询失败返回 VeilError。
/// 注意事项：default_space 可能创建默认空间和目录；多个查询不是同一个事务快照。is_available 仅为 is_dir 检查，不证明读写权限或每个容器存在。
pub(crate) fn list_spaces() -> Result<Vec<SpaceView>, VeilError> {
    let mut store = AppStore::global()?;
    // default：系统设置里的默认空间 ID，用于给视图打默认标记。
    let default = store.default_space()?.id;
    // registrations：全部容器登记，之后按 space_id 分组挂到各空间下。
    let registrations = store.registrations()?;
    Ok(store
        .spaces()?
        .into_iter()
        .map(|s| {
            // 逐空间组装视图：目录可用才挂容器清单。
            let path = s.local_path.unwrap_or_default();
            // is_available：目录已绑定且当前磁盘上确实存在。
            let is_available = !path.as_os_str().is_empty() && path.is_dir();
            // 该空间下的容器：筛选登记表，拼出容器目录路径。
            let containers = if is_available {
                registrations
                    .iter()
                    .filter(|r| r.space_id == s.id)
                    .map(|r| ContainerSummary {
                        id: r.div_id.clone(),
                        name: r.cached_name.clone(),
                        path: path.join(&r.div_id).to_string_lossy().into_owned(),
                    })
                    .collect()
            } else {
                Vec::new()
            };
            SpaceView {
                is_default: s.id == default,
                id: s.id,
                name: s.name,
                path: path.to_string_lossy().into_owned(),
                is_available,
                containers,
            }
        })
        .collect())
}
