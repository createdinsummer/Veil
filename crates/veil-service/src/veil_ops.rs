//! 容器数据库、生命周期与文件租约共用的管理器，保留原 Rust 类型路径。具体操作实现按功能放在 container 和 file。
use crate::error::{Result, VeilError};
use crate::storage::{
    container::{self, ContainerDb, Node},
    invalid, json,
    locks::{self, LeaseGuard, LockManager, LockMode, LockOptions},
    now,
};
use rusqlite::params;
use std::{collections::HashSet, fs, path::PathBuf};
use zeroize::Zeroizing;

/// 垃圾清理时单批 SQL 查询/删除的候选对象数量上限，
/// 分批处理可避免单条 SQL 绑定过多参数，也降低单轮占库时间。
const CLEANUP_QUERY_BATCH_SIZE: usize = 256;

pub use crate::file::import::{AddFileSpec, LockedDirectory};
pub(crate) use crate::file::import::{ImportBatchContext, QueuedImport};

pub use veil_protocol::command::{ContainerPathKind, MovedPathKind, RemovedPathKind};

/// 容器生命周期操作的门面（统一入口）。
///
/// 业务定位：所有对单个容器的高级业务操作（创建、解锁、文件增删改查、
/// 改密、清理）都通过 VeilManager 发起；它本身只记录容器目录位置，
/// 权威状态都放在磁盘上的 veil.db 里，不长期持有数据库连接。
///
/// 核心成员整体作用：
/// - veil_dir：调用方提供的容器路径，可相对，内有 veil.db 与随机命名 .enc 密文
/// - expected_veil_id：期望的容器稳定 ID；设置后每次解锁都核对真实身份，防止目录被换包
/// - lock_options：等锁期限与取消信号，不设置固定租约有效时长或后台续租间隔
///
/// 使用场景：CLI / 桌面端 / 移动端各自构造一个 VeilManager 指向目标
/// 容器目录，每次操作临时打开数据库、完成后关闭，从而支持多进程
/// 并发访问同一容器。
#[derive(Clone)]
pub struct VeilManager {
    /// 原样保存的容器目录路径，可相对或绝对；权威业务状态位于其 veil.db。
    pub veil_dir: PathBuf,
    /// 期望的容器稳定 ID；None 表示不校验身份（如新建容器场景）。
    pub(crate) expected_veil_id: Option<String>,
    /// 文件租约参数集合，控制锁等待时间、取消行为等。
    pub(crate) lock_options: LockOptions,
}

/// 沿容器逻辑路径找到可继续补建子目录的最深现存目录。
/// 入参：conn 为调用方连接/事务；path（&str）为已规范化的目录路径，可为空表示根。
/// 返回值：Node，首段缺失前最后一个现存目录，路径全存在时为目标目录。
/// 异常：根缺失、途中遇到非目录或查询失败返回错误。
/// 注意事项：跳过空分段，不处理“..”含义，合法性由调用方保证；查询本身不申请目录租约。
pub(crate) fn deepest_directory(conn: &rusqlite::Connection, path: &str) -> Result<Node> {
    // prefix：逐段累积已走到的路径前缀，用于查询下一级是否仍存在。
    let mut prefix = String::new();
    // current：目前确认存在的最深目录节点，起点是根目录。
    let mut current = container::resolve(conn, "")?.ok_or_else(|| invalid("根目录缺失"))?;
    // 沿路径逐段下钻：能查到目录就更新 current；查到文件报错；查不到即停。
    for part in path.split('/').filter(|part| !part.is_empty()) {
        if !prefix.is_empty() {
            prefix.push('/');
        }
        prefix.push_str(part);
        match container::resolve(conn, &prefix)? {
            Some(node) if node.kind == "directory" => current = node,
            Some(_) => return Err(invalid("父路径是文件")),
            None => break,
        }
    }
    Ok(current)
}

impl VeilManager {
    /// 构造面向一个容器目录的业务入口，不绑定预期身份。
    /// 入参：veil_dir（PathBuf）为调用方提供的目录，可相对、可尚不存在。
    /// 返回值：VeilManager，采用默认30秒等锁策略和无预期 ID。
    /// 异常：无错误返回。
    /// 注意事项：仅保存路径，不绝对化、不建库、不验密码；真正操作时另行检查。
    pub fn new(veil_dir: PathBuf) -> Self {
        Self {
            veil_dir,
            expected_veil_id: None,
            lock_options: locks::default_options(),
        }
    }
    /// 构造绑定期望容器身份的业务入口，防止操作错误目录副本。
    /// 入参：veil_dir（PathBuf）为容器目录，保留原路径；veil_id（impl `Into<String>`）为期望身份。
    /// 返回值：带 expected_veil_id 的 VeilManager。
    /// 异常：无错误返回，不在此校验 UUID。
    /// 注意事项：后续开库才比较实际身份；构造不加锁、不证明目录可用。
    pub fn for_veil(veil_dir: PathBuf, veil_id: impl Into<String>) -> Self {
        Self {
            veil_dir,
            expected_veil_id: Some(veil_id.into()),
            lock_options: locks::default_options(),
        }
    }
    /// 替换后续申请资源租约的等待和取消策略。
    /// 入参：self 按值消费；options（LockOptions）包含 timeout 和可选 cancellation。
    /// 返回值：更新选项后的 VeilManager。
    /// 异常：无错误返回。
    /// 注意事项：不控制固定租约时长或续租间隔，也不改变已申请的守卫；timeout=None 可无限等锁。
    pub fn with_lock_options(mut self, options: LockOptions) -> Self {
        self.lock_options = options;
        self
    }
    /// 解锁当前容器并尝试刷新本机展示登记。
    /// 入参：self 提供目录及可选预期身份；password（&str）为 SQLCipher 数据库密码。
    /// 返回值：成功返回 ContainerDb，供调用方执行业务。
    /// 异常：密码、身份、格式、数据库或生命周期锁等开库错误传播。
    /// 注意事项：缓存刷新失败在包装函数记录后被此入口忽略；本机位置冲突也不能仅凭 open_db 成功排除。底层可缓存连接和受保护的密码副本，不等于返回后销毁所有密码副本。
    pub(crate) fn open_db(&self, password: &str) -> Result<ContainerDb> {
        let db = ContainerDb::open(&self.veil_dir, password, self.expected_veil_id.as_deref())?;
        // 展示缓存更新失败不影响独立容器解锁，也不能替代容器业务状态。
        let _ = self.refresh_local_cache(&db);
        Ok(db)
    }
    /// 执行本机缓存刷新并统一记录失败告警。
    /// 入参：self 提供实际目录；db（&ContainerDb）为已解锁来源。
    /// 返回值：原样返回内部 `Result<(), VeilError>`。
    /// 异常：内部位置/缓存/数据库或文件系统错误记录告警后仍返回 Err。
    /// 注意事项：本函数没有吞掉错误；open_db 或 rename_container 等调用点自行忽略。日志不构成登记成功证明。
    pub(crate) fn refresh_local_cache(&self, db: &ContainerDb) -> Result<()> {
        let result = self.refresh_local_cache_inner(db);
        if let Err(error) = &result {
            veil_core::logging::failure(
                veil_core::logging::Level::Warn,
                "service",
                "refresh_local_cache",
                "REFRESH_LOCAL_CACHE_FAILED",
                error,
                &[("database", veil_core::logging::Field::Path(&self.veil_dir))],
            );
        }
        result
    }
    /// 将已登记且位置一致的容器真实名称、创建时间与最近访问同步到应用库。
    /// 入参：self 提供当前目录；db 为读取身份/名称/创建时间的容器库。
    /// 返回值：更新完成为 Ok(())；应用库文件不存在或容器未登记时跳过成功。
    /// 异常：本机登记位置不一致为 VeilIdConflict；路径、未绑定空间、时间转换、JSON或 SQL 等错误传播。
    /// 注意事项：登记名称、身份缓存、最近记录分步写入，不保证整体原子；前一步成功后后一步仍可能失败。仅操作已登记容器，不自动接管未登记副本。
    fn refresh_local_cache_inner(&self, db: &ContainerDb) -> Result<()> {
        use crate::storage::app::{AppStore, RecentContainer, app_data_dir};
        let directory = app_data_dir()?;
        if !directory.join(veil_core::database::APP_DB).try_exists()? {
            return Ok(());
        }
        let mut store = AppStore::open(&directory)?;
        let (identity, name, created, _) = db.info()?;
        let Some(registration) = store
            .registrations()?
            .into_iter()
            .find(|r| r.div_id == identity)
        else {
            return Ok(());
        };
        let registered = store
            .spaces()?
            .into_iter()
            .find(|s| s.id == registration.space_id)
            .and_then(|s| s.local_path)
            .ok_or_else(|| invalid("空间未绑定本机目录"))?
            .join(&identity);
        let actual = fs::canonicalize(&self.veil_dir)?;
        if fs::canonicalize(registered)? != actual {
            return Err(VeilError::VeilIdConflict(
                "本机登记位置与解锁位置不一致".into(),
            ));
        }
        store.register(&registration.space_id, &identity, &name)?;
        store.cache_container_identity(&identity, &container::timestamp(created)?)?;
        store.set_record(
            "recent_div",
            &identity,
            &RecentContainer {
                id: identity.clone(),
                name,
                path: actual.to_string_lossy().into_owned(),
            },
        )?;
        Ok(())
    }
    /// 构造访问本容器租约表的管理器。
    /// 入参：password（&str）为开库所需密码，内部复制到受零化包装存储。
    /// 返回值：LockManager，采用本 VeilManager 的等待/取消策略。
    /// 异常：无错误返回，不在此验密码。
    /// 注意事项：构造不申请锁，密码副本可随守卫和续租线程保留。
    pub(crate) fn lock_manager(&self, password: &str) -> LockManager {
        LockManager::new(&self.veil_dir, password).with_options(self.lock_options.clone())
    }

    /// 解析文件身份、申请指定模式租约后重新开库读取当前节点和解密密钥。
    /// 入参：name（&str）为容器文件路径；password 为数据库密码；mode（LockMode）为读取所需模式，导出SharedWrite、普通预览ReadOnly、稳定比较Read。
    /// 返回值：(ContainerDb, Node, LeaseGuard, `Zeroizing<[u8;32]>`)：已开库、加锁后重读节点、守卫及密钥副本。
    /// 异常：文件不存在、密码/容器身份变化、租约/凭证/密钥或数据库失败返回错误。
    /// 注意事项：等锁后按原节点ID重读，并不要求节点与等锁前所有字段相同。ReadOnly不建租约行、不能阻止写；调用方读取/发布前后仍按模式验证。
    pub(crate) fn read_locked(
        &self,
        name: &str,
        password: &str,
        mode: LockMode,
    ) -> Result<(ContainerDb, Node, LeaseGuard, Zeroizing<[u8; 32]>)> {
        let db = self.open_db(password)?;
        let identity = db.info()?.0;
        let node = db
            .resolve(name)?
            .filter(|n| n.kind == "file")
            .ok_or_else(|| VeilError::FileNotFound(name.into()))?;
        let guard = self
            .lock_manager(password)
            .acquire(std::slice::from_ref(&node.id), mode)?;
        drop(db);
        let db = self.open_db(password)?;
        if db.info()?.0 != identity {
            return Err(VeilError::VeilIdConflict("读取期间容器身份已变化".into()));
        }
        for credential in guard.credentials()? {
            locks::validate(&db.conn, &credential, Some(mode))?;
        }
        let node = db
            .node(&node.id)?
            .ok_or_else(|| VeilError::FileNotFound(name.into()))?;
        let key = db
            .keys()?
            .into_iter()
            .find(|k| Some(&k.key_id) == node.key_id.as_ref())
            .ok_or_else(|| invalid("文件引用未知密钥"))?
            .material()?;
        Ok((db, node, guard, key))
    }

    /// 同步覆盖、轮换确认提交后，只复核本次替换的旧密文，不扫描容器或暂存区。
    /// 无效名称、尚有引用或仍被租约保护的密文保留。回收失败不把已提交的写入报告为失败，
    /// 后台清理或显式 cleanup 可再次复核。此处不承担安全擦除。
    pub(crate) fn reclaim_replaced<'a>(
        &self,
        db: &ContainerDb,
        names: impl Iterator<Item = &'a str>,
    ) {
        let candidates = names
            .filter_map(|name| {
                container::validate_cipher(name).ok()?;
                let (lock_id, _) = name.split_once('_')?;
                Some((
                    self.veil_dir.join(name),
                    name.to_owned(),
                    lock_id.to_owned(),
                ))
            })
            .collect::<Vec<_>>();
        if let Err(error) = Self::remove_unreferenced(db, &candidates) {
            veil_core::logging::failure(
                veil_core::logging::Level::Warn,
                "service",
                "reclaim_replaced",
                "CLEANUP_FAILED",
                &error,
                &[],
            );
        }
    }

    /// 批量复核候选密文的最新数据库引用及租约，数据库忙时留待下一轮。
    /// 调用者负责验证协议名称，传入路径、密文名和发布时的锁 ID。
    fn remove_unreferenced(
        db: &ContainerDb,
        orphaned_files: &[(PathBuf, String, String)],
    ) -> Result<usize> {
        let mut removed = 0;
        for candidates in orphaned_files.chunks(CLEANUP_QUERY_BATCH_SIZE) {
            // 分批复核孤儿密文：一次 SQL 批量查出"仍被引用"或"租约仍有效"的保护集合。
            let names = candidates
                .iter()
                .map(|(_, name, _)| name)
                .collect::<Vec<_>>();
            let lock_ids = candidates
                .iter()
                .map(|(_, _, lock_id)| lock_id)
                .collect::<Vec<_>>();
            let names = json(&names)?;
            let lock_ids = json(&lock_ids)?;
            // protected：('file',密文名) 表示仍被引用；('lock',lock_id) 表示租约未过期。
            let protected = match (|| -> rusqlite::Result<Vec<(String, String)>> {
                let mut query = db.conn.prepare(
                    "SELECT 'file',cipher_name FROM file_info WHERE cipher_name IN (SELECT value FROM json_each(?1)) UNION ALL SELECT 'lock',lock_id FROM operation_locks WHERE lock_id IN (SELECT value FROM json_each(?2)) AND expires_at>?3",
                )?;
                query
                    .query_map(params![names, lock_ids, now()], |row| {
                        Ok((row.get(0)?, row.get(1)?))
                    })?
                    .collect()
            })() {
                Ok(protected) => protected,
                Err(error)
                    if matches!(
                        error.sqlite_error_code(),
                        Some(
                            rusqlite::ErrorCode::DatabaseBusy | rusqlite::ErrorCode::DatabaseLocked
                        )
                    ) =>
                {
                    // 数据库正忙：整批跳过，留待下一轮清理。
                    continue;
                }
                Err(error) => return Err(error.into()),
            };
            let protected = protected.into_iter().collect::<HashSet<_>>();
            for (path, name, lock_id) in candidates {
                // 只删除既无数据库引用、又无有效租约保护的密文。
                if !protected.contains(&("file".to_owned(), name.clone()))
                    && !protected.contains(&("lock".to_owned(), lock_id.clone()))
                {
                    match fs::remove_file(path) {
                        Ok(()) => removed += 1,
                        // 另一回收者可能已经处理同一个已失效的引用。
                        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
                        Err(e) => return Err(e.into()),
                    }
                }
            }
        }
        Ok(removed)
    }

    /// 尝试回收协议识别的无引用密文和失效暂存目录，并记录失败告警。
    /// 入参：password 为容器密码。
    /// 返回值：usize为本轮成功删除对象数；开库遇数据库忙返回0。
    /// 异常：内部失败告警后原样返回Err，并非吞掉错误；错误前可能已删除部分对象。
    /// 注意事项：不是常驻定时服务，不保证自动下一轮执行；不承担安全擦除，未知文件保留。
    pub fn cleanup(&self, password: &str) -> Result<usize> {
        let result = self.cleanup_inner(password);
        if let Err(error) = &result {
            veil_core::logging::failure(
                veil_core::logging::Level::Warn,
                "service",
                "cleanup",
                "CLEANUP_FAILED",
                error,
                &[("database", veil_core::logging::Field::Path(&self.veil_dir))],
            );
        }
        result
    }
    /// 按数据库引用和租约期限复核候选，再分批物理清理。
    /// 入参：self提供目录/可选身份；password 为开库密码。
    /// 返回值：成功返回删除对象总数，单个暂存目录及其内容整体计1；忙批次跳过。
    /// 异常：非忙数据库错误、扫描/序列化/删除失败返回VeilError，先前已删对象不回滚。
    /// 注意事项：开库零等待；候选先全部收集到内存，再每256项批量查保护集。查保护与磁盘删除不在共同事务，依赖文件名/租约写入协议；不主动探测持有者存活。
    fn cleanup_inner(&self, password: &str) -> Result<usize> {
        let db = match ContainerDb::open_with_timeout(
            &self.veil_dir,
            password,
            self.expected_veil_id.as_deref(),
            std::time::Duration::ZERO,
        ) {
            Ok(db) => db,
            Err(VeilError::Database(error))
                if matches!(
                    error.sqlite_error_code(),
                    Some(rusqlite::ErrorCode::DatabaseBusy | rusqlite::ErrorCode::DatabaseLocked)
                ) =>
            {
                return Ok(0);
            }
            Err(error) => return Err(error),
        };
        // 初始快照中仍被引用的密文可以直接保留；候选项还会逐个只读复核。
        let referenced: HashSet<String> = {
            let mut query = db
                .conn
                .prepare("SELECT cipher_name FROM file_info WHERE cipher_name IS NOT NULL")?;
            query
                .query_map([], |row| row.get(0))?
                .collect::<rusqlite::Result<_>>()?
        };
        // orphaned_files：磁盘上有、数据库未引用的候选密文 (路径, 文件名, lock_id)。
        let mut orphaned_files = Vec::new();
        for entry in fs::read_dir(&self.veil_dir)? {
            // 遍历容器目录：只认形如 <lock_id>_<uuid>.enc 的协议密文，
            // 其余文件（如 veil.db、日志）一律跳过不动。
            let entry = entry?;
            let name = entry.file_name().to_string_lossy().into_owned();
            if !entry.file_type()?.is_file() || container::validate_cipher(&name).is_err() {
                continue;
            }
            // 数据库仍引用的密文直接跳过。
            if referenced.contains(&name) {
                continue;
            }
            // 从密文文件名取出 lock_id，用于随后核对对应租约是否仍有效。
            let lock_id = name.split('_').next().unwrap().to_owned();
            orphaned_files.push((entry.path(), name, lock_id));
        }
        // staging_directories：.staging 下以 lock_id（UUID）命名的暂存目录。
        let mut staging_directories = Vec::new();
        let staging = self.veil_dir.join(".staging");
        if staging.is_dir() {
            for entry in fs::read_dir(&staging)? {
                // 只认 UUID 命名的子目录（与租约 lock_id 对应），其他目录保留。
                let entry = entry?;
                let name = entry.file_name().to_string_lossy().into_owned();
                if !entry.file_type()?.is_dir() || !crate::metadata::is_uuid_v4(&name) {
                    continue;
                }
                staging_directories.push((entry.path(), name));
            }
        }
        // removed：本轮实际删除的对象计数。
        let mut removed = Self::remove_unreferenced(&db, &orphaned_files)?;
        for candidates in staging_directories.chunks(CLEANUP_QUERY_BATCH_SIZE) {
            // 分批复核暂存目录：只删对应租约已失效的目录。
            let lock_ids = candidates
                .iter()
                .map(|(_, lock_id)| lock_id)
                .collect::<Vec<_>>();
            let lock_ids = json(&lock_ids)?;
            // active：仍持有未过期租约的 lock_id 集合，其暂存目录不能动。
            let active = match (|| -> rusqlite::Result<HashSet<String>> {
                let mut query = db.conn.prepare(
                    "SELECT lock_id FROM operation_locks WHERE lock_id IN (SELECT value FROM json_each(?1)) AND expires_at>?2",
                )?;
                query
                    .query_map(params![lock_ids, now()], |row| row.get(0))?
                    .collect()
            })() {
                Ok(active) => active,
                Err(error)
                    if matches!(
                        error.sqlite_error_code(),
                        Some(
                            rusqlite::ErrorCode::DatabaseBusy | rusqlite::ErrorCode::DatabaseLocked
                        )
                    ) =>
                {
                    // 数据库正忙：整批跳过，留待下一轮清理。
                    continue;
                }
                Err(error) => return Err(error.into()),
            };
            for (path, lock_id) in candidates {
                // 租约已过期的暂存目录整体删除（含残留半成品密文）。
                if !active.contains(lock_id) {
                    fs::remove_dir_all(path)?;
                    removed += 1;
                }
            }
        }
        Ok(removed)
    }
}
/// 把规范化文件逻辑路径拆为父路径与单级名称。
/// 入参：path（&str）为已校验内部路径。
/// 返回值：(&str,&str)，按最后一个“/”拆分；无分隔符返回空父路径及原文。
/// 异常：无错误返回。
/// 注意事项：不验证空串、根路径、非法组件，返回借用不能超出输入寿命。
pub(crate) fn split_parent(path: &str) -> (&str, &str) {
    path.rsplit_once('/').unwrap_or(("", path))
}
/// 把容器内部的逻辑路径（不是宿主机路径）标准化为统一的相对形式，结果形如 `a/b/c`。
/// 规则：
/// - 去掉结尾的 `/`：`"a/b/"` → `"a/b"`；
/// - 丢弃 `.` 段：`"a/./b"` → `"a/b"`；
/// - 拒绝开头 `/` 或 `\`，以及任何 `\`、NUL；
/// - 拒绝空段（`"a//b"`）和 `..`（`"a/../b"`），防止路径穿越；
/// - 清理后为空（`""`、`"."`、`"/"`）返回错误。
/// 不会改变大小写、空白或 Unicode 形式，也不检查路径是否在容器中真实存在。
///
/// 入参：path（&str）为非空逻辑路径，禁止首斜杠/反斜杠、任何反斜杠或NUL；允许尾斜杠及“.”组件。
/// 返回值：去掉全部尾斜杠及“.”组件后，用“/”拼接的非空String。
/// 异常：绝对样式、空组件、任何“..”或清理后为空返回参数错误。
/// 注意事项：不接受空串、“.”或“/”作为根，需根语义的入口须自行转换（例如约定空串表示容器根目录）；不在此检查文件名长度、控制字符或文件系统平台保留名。
pub fn normalize_veil_dir(path: &str) -> Result<String> {
    if path.is_empty() || path.starts_with(['/', '\\']) || path.contains(['\\', '\0']) {
        return Err(invalid("容器路径无效"));
    }
    let path = path.trim_end_matches('/');
    // parts：规范化后的路径分段，逐段校验后重新拼接。
    let mut parts = Vec::new();
    for part in path.split('/') {
        // "." 分段直接丢弃（表示当前目录，不影响语义）。
        if part == "." {
            continue;
        }
        // 空分段（双斜杠）与 ".." 一律拒绝，防止路径穿越。
        if part.is_empty() || part == ".." {
            return Err(invalid("容器路径包含无效节点名称"));
        }
        parts.push(part);
    }
    if parts.is_empty() {
        return Err(invalid("路径为空"));
    }
    Ok(parts.join("/"))
}

/// 在测试或故障注入构建中触发指定阶段的模拟故障点。
/// 入参：stage（&str）为与测试约定的阶段标签。
/// 返回值：无；普通构建不调用fault_point。
/// 异常：启用时按底层故障配置可能panic等，原样传播。
/// 注意事项：不用于正常业务错误处理；普通构建空操作，不能据注释承诺所有构建/优化级别均零开销。
pub(crate) fn fault(stage: &str) {
    #[cfg(any(test, feature = "fault-injection"))]
    {
        veil_core::fsutil::fault_point(stage);
    }
    #[cfg(not(any(test, feature = "fault-injection")))]
    let _ = stage;
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::storage::id;

    #[test]
    fn reclaim_only_replaced_ciphers_without_references_or_live_leases() {
        let (_root, manager, _service, _source) = crate::session::stream_import_fixture();
        let db = manager.open_db("password").unwrap();
        let node = db.resolve("file").unwrap().unwrap();
        let current = node.cipher().unwrap();
        let guard = LockManager::new(&manager.veil_dir, "password")
            .acquire(std::slice::from_ref(&node.id), LockMode::SharedWrite)
            .unwrap();
        let active = format!("{}_{}.enc", guard.credentials().unwrap()[0].lock_id, id());
        let replaced = format!("{}_{}.enc", id(), id());
        let unrelated = format!("{}_{}.enc", id(), id());
        for name in [&active, &replaced, &unrelated, "unrecognized.enc"] {
            fs::write(manager.veil_dir.join(name), b"keep").unwrap();
        }
        manager.reclaim_replaced(
            &db,
            [current, &active, &replaced, "unrecognized.enc"].into_iter(),
        );
        assert!(!manager.veil_dir.join(&replaced).exists());
        for name in [current, &active, &unrelated, "unrecognized.enc"] {
            assert!(manager.veil_dir.join(name).is_file(), "{name}");
        }
        drop(guard);
        manager.reclaim_replaced(&db, [active.as_str()].into_iter());
        assert!(!manager.veil_dir.join(active).exists());
    }
}
