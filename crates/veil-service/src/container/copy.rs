//! 跨空间复制出新身份的容器。串行化会话变更，保留源目录及原登记。

use crate::spaces::ensure_space_available;
use crate::{ServiceError, VeilService};
use crate::{config::AppConfig, error::VeilError, storage::app::AppStore, workflow::CreateOptions};
use rusqlite::TransactionBehavior;

/// 兼容 MoveContainer。口令仅在本次验证和复制期间借用，错误交给调用方核对目标。
pub(crate) fn execute(
    service: &VeilService,
    id: &str,
    target_space: &str,
    password: &str,
) -> Result<(), ServiceError> {
    service.run("MoveContainer", || {
        veil_core::logging::remember_sensitive(password);
        let _session_change = service
            .tasks
            .serial
            .lock()
            .map_err(|_| ServiceError::StateUnavailable)?;
        Ok(move_container(id, target_space, password)?)
    })
}

/// 按产品“移动容器”入口语义，在目标空间生成独立身份副本，保留源容器。
/// 入参：identity 为源容器 UUID；target_space 为目标空间唯一 ID/名称；password 为源数据库密码，也用于副本。
/// 返回值：副本创建、验证、登记及两端租约显式释放均成功返回 Ok(())。
/// 异常：源/空间无效、密码/锁/复制/认证/登记/清理失败返回 VeilError；清理失败可能附带残留路径。
/// 注意事项：复制前后核验源读租约；新 ID 不代表新文件密钥，副本保留原文件密钥。成功登记后的释放失败也会使本方法返回错误，此时副本可能已经完整存在。
pub fn move_container(identity: &str, target_space: &str, password: &str) -> Result<(), VeilError> {
    use crate::storage::{
        container::ContainerDb,
        invalid,
        locks::{self, LockManager, LockMode},
    };
    crate::work::validate_veil_id(identity)?;
    let store = AppStore::global()?;
    // registration：源的登记记录（决定源空间与目录位置）。
    let registration = store
        .registrations()?
        .into_iter()
        .find(|r| r.div_id == identity)
        .ok_or_else(|| invalid("容器尚未登记"))?;
    let spaces = store.spaces()?;
    let source_space = spaces
        .iter()
        .find(|s| s.id == registration.space_id)
        .ok_or_else(|| invalid("原空间不存在"))?;
    // 源、目标空间都持共享生命周期锁：复制期间两边空间都不能被删除。
    let _source_space_lock = store.acquire_space_shared_lock(&source_space.id)?;
    let _target_space_lock = store.acquire_space_shared_lock(target_space)?;
    ensure_space_available(target_space)?;
    // source：源容器目录路径（空间目录 + 容器 ID）。
    let source = source_space
        .local_path
        .as_ref()
        .ok_or_else(|| invalid("原空间未绑定"))?
        .join(identity);
    // 源数据库必须是普通文件（非符号链接），复制才能逐字节可靠。
    ensure_regular_container_database(&source)?;
    let source_db = ContainerDb::open(&source, password, Some(identity))?;
    // name：源容器名称，复制后沿用。
    let name = source_db.info()?.1;
    let link = AppConfig::config_path()?
        .parent()
        .unwrap()
        .join("links")
        .join(format!("{}.veil-link", crate::storage::id()));
    // 创建计划生成新 ID，并检查目标容器不存在；此时不创建空数据库或登记。
    let plan = super::create::prepare_create(CreateOptions {
        target: &name,
        link_output: link.to_str(),
        work_name: Some(target_space),
        work_root: None,
        dedicated: false,
        portable: false,
    })
    .map_err(|error| invalid(&error.to_string()))?;
    let destination = plan.directory().to_path_buf();
    // 从此处到复制结束持有源容器共享生命周期锁，与遵守本机协议的删除请求互斥。
    let _source_lifecycle_lock = store.acquire_container_shared_lock(identity)?;
    // 源读租约阻止遵守资源租约协议的业务写入/改密；租约自身仍可能续期，不能当成 OS 文件快照。
    let source_guard = LockManager::new(&source, password).acquire_container(LockMode::Read)?;
    // target_guard：目标容器排他锁；owned_target：本次是否已创建目标。
    let mut target_guard = None;
    let mut owned_target = false;
    let result = super::create::commit_create_with_initializer(
        plan,
        password,
        |directory, id, name, password| {
            // 初始化回调：在创建流程占位的目录内完成"复制 + 校验"。
            owned_target = true;
            // 复制前复核源读租约凭证仍有效。
            for credential in source_guard.credentials()? {
                locks::validate(&source_db.conn, &credential, Some(LockMode::Read))?;
            }
            // 先复制 DB 并修正新身份、清除源锁，再对该目标 DB 加锁。
            copy_container_database(&source_db, directory, id, name, password)?;
            // 目标排他锁：加锁后复制密文树，期间目标不被并发改动。
            let guard = LockManager::new(directory, password).acquire_container(LockMode::Write)?;
            copy_container_tree(&source, directory)?;
            // 认证校验：身份、目录树、引用文件与密文完整可解密。
            verify_container_copy(directory, password, id)?;
            let target = ContainerDb::open(directory, password, Some(id))?;
            // 复核两端租约仍有效后，把目标元数据交回创建流程登记。
            for credential in source_guard.credentials()? {
                locks::validate(&source_db.conn, &credential, Some(LockMode::Read))?;
            }
            for credential in guard.credentials()? {
                locks::validate(&target.conn, &credential, Some(LockMode::Write))?;
            }
            let metadata = target.metadata()?;
            target_guard = Some(guard);
            Ok(metadata)
        },
    );
    if let Err(error) = result {
        drop(target_guard.take());
        // 初始化失败由创建流程回收；登记阶段失败则清理本次已拥有的目标。
        if owned_target && destination.try_exists()? {
            let target_id = destination.file_name().unwrap().to_string_lossy();
            // 目标已登记走正式删除；未登记则使缓存失效后直接删目录。
            let cleanup = if store.registrations()?.iter().any(|r| r.div_id == target_id) {
                super::delete::delete_container(&target_id)
            } else {
                veil_core::database::invalidate(
                    &destination.join(veil_core::database::CONTAINER_DB),
                );
                std::fs::remove_dir_all(&destination).map_err(VeilError::from)
            };
            if let Err(cleanup) = cleanup {
                // 清理也失败：错误里带回残留路径，用户可手动处理。
                return Err(invalid(&format!(
                    "复制失败：{error}；目标残留 {} 清理失败：{cleanup}",
                    destination.display()
                )));
            }
        }
        return Err(invalid(&error.to_string()));
    }
    // 成功：释放两端容器租约（源会话与登记保持不变）。
    if let Some(guard) = target_guard {
        guard.release()?;
    }
    source_guard.release()?;
    Ok(())
}

/// 复制源加密数据库并把副本身份改为新容器，清除源租约记录。
/// 入参：source（&ContainerDb）提供源目录；destination（&Path）为已占位目标目录；identity 为新 UUID；name 为副本名称；password 为打开复制数据库的密码。
/// 返回值：完整性检查、身份更新事务及同步请求成功返回 Ok(())。
/// 异常：目标文件已存在、复制/解锁/完整性检查/SQL/同步失败返回 VeilError。
/// 注意事项：调用方须维持源读租约及文件一致性；目标先 create_new 再复制，失败不自动删目标。副本沿用原内容与密钥，不执行重新加密。
fn copy_container_database(
    source: &crate::storage::container::ContainerDb,
    destination: &std::path::Path,
    identity: &str,
    name: &str,
    password: &str,
) -> Result<(), VeilError> {
    use crate::storage::{invalid, now};
    crate::work::validate_veil_id(identity)?;
    let path = destination.join(veil_core::database::CONTAINER_DB);
    // 禁止覆盖任何已有目标 DB；目录由创建流程原子占位。
    // create_new：目标文件必须不存在，防止误覆盖已登记容器。
    let file = std::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(&path)?;
    drop(file);
    // 直接复制数据库主文件；本方法不开启源事务，源稳定性依赖调用方协调，复制后再校验目标完整性。
    copy_database_file(source, &path)?;
    let mut target = veil_core::database::open(&path, Some(password), false)?;
    // 完整性检查：复制结果必须是结构完整的 SQLite 库。
    let integrity: String = target.query_row("PRAGMA integrity_check", [], |row| row.get(0))?;
    if integrity != "ok" {
        return Err(invalid("容器数据库文件副本完整性校验失败"));
    }
    let tx = target.transaction_with_behavior(TransactionBehavior::Immediate)?;
    // 事务内改身份：新 veil_id、沿用名称、重置创建时间。
    tx.execute(
        "UPDATE div_info SET veil_id=?1,name=?2,created_at=?3 WHERE id=1",
        rusqlite::params![identity, name, now()],
    )?;
    // 清空源设备的运行锁：导出的副本不保留原设备锁记录。
    tx.execute("DELETE FROM operation_locks", [])?;
    tx.commit()?;
    drop(target);
    // 使后续打开不再复用旧缓存并请求同步；已借出的连接不因 invalidate 被强制关闭。
    veil_core::database::invalidate(&path);
    veil_core::fsutil::sync_file(&std::fs::File::open(&path)?)?;
    veil_core::fsutil::sync_directory(destination)?;
    Ok(())
}

/// 逐字节复制源数据库主文件，并核对复制字节数。
/// 入参：source（&ContainerDb）提供源数据库目录；destination（&Path）为目标数据库文件路径。
/// 返回值：复制数与事先读取的源长度一致且同步目标成功返回 Ok(())。
/// 异常：元数据、复制、同步失败或长度不一致返回错误。
/// 注意事项：直接写目标，已有目标可被覆盖；无暂存发布及失败清理。调用方负责源稳定性，方法不复制 WAL/日志，也不启动 SQLite 备份事务。
fn copy_database_file(
    source: &crate::storage::container::ContainerDb,
    destination: &std::path::Path,
) -> Result<(), VeilError> {
    let source_path = source.directory.join(veil_core::database::CONTAINER_DB);
    // expected：源文件字节数，复制后必须完全一致。
    let expected = std::fs::metadata(&source_path)?.len();
    let copied = std::fs::copy(&source_path, destination)?;
    if copied != expected {
        return Err(crate::storage::invalid("容器数据库文件复制长度不一致"));
    }
    veil_core::fsutil::sync_file(&std::fs::File::open(destination)?)?;
    Ok(())
}

/// 检查容器主数据库入口当前是否为普通文件。
/// 入参：directory（&Path）为容器根目录。
/// 返回值：veil.db 是非符号链接普通文件时返回 Ok(())。
/// 异常：缺失/无法读取元数据或类型无效时返回错误。
/// 注意事项：仅检查这一刻的文件类型，不打开数据库、不验证密码，也无法防止随后外部替换。
fn ensure_regular_container_database(directory: &std::path::Path) -> Result<(), VeilError> {
    let metadata = std::fs::symlink_metadata(directory.join(veil_core::database::CONTAINER_DB))?;
    if metadata.file_type().is_symlink() || !metadata.is_file() {
        return Err(crate::storage::invalid("容器数据库文件无效"));
    }
    Ok(())
}

/// 把源容器的非数据库目录树复制到已占位副本。
/// 入参：source（&Path）为源根目录；destination（&Path）为已存在目标目录。
/// 返回值：子树复制、权限设置及同步请求完成返回 Ok(())。
/// 异常：符号链接、特殊文件、目标已存在或遍历/复制/权限/同步失败返回错误。
/// 注意事项：根层跳过主库及 journal/wal/shm；其他普通文件和目录包括暂存项都会复制。无内置取消或清理，失败留下部分副本由上层处理。
fn copy_container_tree(
    source: &std::path::Path,
    destination: &std::path::Path,
) -> Result<(), VeilError> {
    use crate::storage::invalid;
    use std::fs;

    /// 复制当前层的每个文件或子目录，保持副本相对位置。
    /// 入参：source/destination（&Path）为对应层源/目标目录；root（bool）为 true 时跳过根层数据库及日志。
    /// 返回值：本层所有子项及其子树复制并请求同步完成返回 Ok(())。
    /// 异常：目录项读取、类型检查、目标占用、文件长度/权限/同步问题返回错误。
    /// 注意事项：条目按文件名排序后处理；目录递归不比较长度，普通文件才校验复制长度。不提供整体原子性或取消。
    fn copy_directory(
        source: &std::path::Path,
        destination: &std::path::Path,
        root: bool,
    ) -> Result<(), VeilError> {
        use crate::storage::invalid;
        use std::{fs, io};
        // entries：本层目录项，按文件名排序复制（便于一致性校验）。
        let mut entries = fs::read_dir(source)?.collect::<std::io::Result<Vec<_>>>()?;
        entries.sort_by_key(|entry| entry.file_name());
        for entry in entries {
            // 每项为当前层的一个磁盘条目：目录递归，普通文件流式复制并校验长度，均请求同步。
            let source_path = entry.path();
            let name = entry.file_name();
            // 根层跳过数据库文件：它已由 copy_container_database 单独处理。
            if root && name == veil_core::database::CONTAINER_DB {
                continue;
            }
            // 根层跳过数据库日志（journal/wal/shm）：副本是关闭状态，无需日志。
            if root
                && ["veil.db-journal", "veil.db-wal", "veil.db-shm"]
                    .contains(&name.to_string_lossy().as_ref())
            {
                continue;
            }
            let destination_path = destination.join(name);
            let metadata = fs::symlink_metadata(&source_path)?;
            // 符号链接一律拒绝：容器目录里不允许出现可被替换的间接引用。
            if metadata.file_type().is_symlink() {
                return Err(invalid("容器目录中不能包含符号链接"));
            }
            if metadata.is_dir() {
                // 目录：先创建并同步父目录，再递归复制子内容，最后恢复权限。
                fs::create_dir(&destination_path)?;
                veil_core::fsutil::sync_directory(
                    destination_path
                        .parent()
                        .unwrap_or(std::path::Path::new(".")),
                )?;
                copy_directory(&source_path, &destination_path, false)?;
                fs::set_permissions(&destination_path, metadata.permissions())?;
                veil_core::fsutil::sync_directory(&destination_path)?;
            } else if metadata.is_file() {
                // 文件：create_new 保证不覆盖已有目标，流式复制并校验长度。
                let mut input = fs::File::open(&source_path)?;
                let mut output = fs::OpenOptions::new()
                    .write(true)
                    .create_new(true)
                    .open(&destination_path)?;
                let copied = io::copy(&mut input, &mut output)?;
                if copied != metadata.len() {
                    return Err(invalid("容器文件复制长度不一致"));
                }
                fs::set_permissions(&destination_path, metadata.permissions())?;
                veil_core::fsutil::sync_file(&output)?;
                veil_core::fsutil::sync_directory(destination)?;
            } else {
                // 其他类型（设备文件、套接字等）一律拒绝。
                return Err(invalid("容器目录中包含不支持的文件类型"));
            }
        }
        veil_core::fsutil::sync_directory(destination)?;
        Ok(())
    }

    let source_metadata = fs::symlink_metadata(source)?;
    if source_metadata.file_type().is_symlink() || !source_metadata.is_dir() {
        return Err(invalid("原容器目录无效"));
    }
    // 从根开始递归复制，最后恢复根目录权限并同步。
    copy_directory(source, destination, true)?;
    fs::set_permissions(destination, source_metadata.permissions())?;
    veil_core::fsutil::sync_directory(destination)?;
    Ok(())
}

/// 验证副本自身的目录类型、数据库身份和全部引用密文认证。
/// 入参：directory 为副本根目录；password 为数据库密码；identity 为期望新容器 UUID。
/// 返回值：全部引用文件可按存储密钥解密到丢弃输出时返回 Ok(())。
/// 异常：非法目录类型、数据库/身份错误、缺密文/节点/密钥、认证或 I/O 失败返回错误。
/// 注意事项：不与源逐字节或摘要比较；目录类型检查覆盖额外文件，但仅元数据引用的密文做解密认证。明文不落盘，返回元数据含解密密钥须按敏感数据处理。
fn verify_container_copy(
    directory: &std::path::Path,
    password: &str,
    identity: &str,
) -> Result<(), VeilError> {
    use crate::storage::{container::ContainerDb, invalid};

    /// 递归拒绝副本目录中的符号链接与特殊文件。
    /// 入参：directory（&Path）为当前待查子目录。
    /// 返回值：所有后代条目类型均为目录或普通文件返回 Ok(())。
    /// 异常：读取目录/元数据失败，或发现符号链接及特殊文件返回错误。
    /// 注意事项：本函数不读文件内容或认证密文；由外层另行认证引用的加密文件。
    fn validate_tree(directory: &std::path::Path) -> Result<(), VeilError> {
        use crate::storage::invalid;
        for entry in std::fs::read_dir(directory)? {
            let path = entry?.path();
            let metadata = std::fs::symlink_metadata(&path)?;
            if metadata.file_type().is_symlink() {
                return Err(invalid("容器目录中不能包含符号链接"));
            }
            if metadata.is_dir() {
                validate_tree(&path)?;
            } else if !metadata.is_file() {
                return Err(invalid("容器目录中包含不支持的文件类型"));
            }
        }
        Ok(())
    }

    let directory_metadata = std::fs::symlink_metadata(directory)?;
    if directory_metadata.file_type().is_symlink() || !directory_metadata.is_dir() {
        return Err(invalid("目标容器目录无效"));
    }
    validate_tree(directory)?;
    ensure_regular_container_database(directory)?;
    let db = ContainerDb::open(directory, password, Some(identity))?;
    let metadata = db.metadata()?;
    for file in &metadata.files {
        // 逐文件认证：密文必须真实存在且是普通文件。
        let path = directory.join(&file.encrypted_name);
        let entry = std::fs::symlink_metadata(&path)?;
        if entry.file_type().is_symlink() || !entry.is_file() {
            return Err(invalid("目标容器缺少有效的密文文件"));
        }
        // 按节点找到文件密钥。
        let node = db
            .node(&file.file_id)?
            .ok_or_else(|| invalid("文件身份缺失"))?;
        let key = db
            .keys()?
            .into_iter()
            .find(|key| Some(&key.key_id) == node.key_id.as_ref())
            .ok_or_else(|| invalid("文件密钥缺失"))?;
        // 全量解密写入 sink：认证每个分块，不把明文落盘。
        veil_core::file_ops::decrypt_file_to_writer(
            &path,
            &mut std::io::sink(),
            &*key.material()?,
            &file.nonce,
            file.size,
        )?;
    }
    Ok(())
}

/// 数据库文件复制与容器删除流程的测试模块。
#[cfg(test)]
mod database_copy_tests {
    use super::{copy_container_database, copy_database_file};
    use crate::storage::{
        container::ContainerDb,
        locks::{LockManager, LockMode, LockOptions},
    };
    use std::time::Duration;

    /// 验证数据库文件复制是逐字节一致的，且不占用源数据库事务。
    #[test]
    /// 验证复制后的 SQLite 数据库文件逐字节一致，复制过程不要求在源数据库上开启长事务。
    /// 入参：无；由 Rust 测试运行器调用，场景数据在测试体内准备。
    /// 返回值：无；正常执行至末尾表示本场景通过。
    /// 异常：测试准备、业务调用或断言中的 panic 会使测试失败，不作为生产错误返回。
    /// 注意事项：本方法仅验证注释所述场景；涉及的环境和资源按测试体中的方式初始化与清理。
    fn database_file_copy_is_byte_for_byte_without_source_transaction() {
        let root = tempfile::tempdir().unwrap();
        let id = veil_core::metadata::generate_veil_id();
        let directory = root.path().join(&id);
        let source = ContainerDb::create(&directory, &id, "source", "pw").unwrap();
        // original：复制前的源库字节快照，用于事后比对未被破坏。
        let original = std::fs::read(directory.join(veil_core::database::CONTAINER_DB)).unwrap();
        let destination = root.path().join("copied.db");
        copy_database_file(&source, &destination).unwrap();
        assert_eq!(std::fs::read(&destination).unwrap(), original);
        assert!(source.conn.is_autocommit());
        assert!(copy_database_file(&source, root.path()).is_err());
        assert!(source.conn.is_autocommit());
        assert_eq!(
            std::fs::read(directory.join(veil_core::database::CONTAINER_DB)).unwrap(),
            original
        );
    }

    /// 验证"先复制并改身份、清源锁，再加目标锁"的顺序：目标库加锁后
    /// 不能被再次复制覆盖，已有目标锁也不被搬运。
    #[test]
    /// 验证复制数据库先改为新身份并清除源操作租约，再取得目标容器写租约。
    /// 入参：无；由 Rust 测试运行器调用，场景数据在测试体内准备。
    /// 返回值：无；正常执行至末尾表示本场景通过。
    /// 异常：测试准备、业务调用或断言中的 panic 会使测试失败，不作为生产错误返回。
    /// 注意事项：本方法仅验证注释所述场景；涉及的环境和资源按测试体中的方式初始化与清理。
    fn database_is_copied_and_reidentified_before_target_lock() {
        let root = tempfile::tempdir().unwrap();
        let source_id = veil_core::metadata::generate_veil_id();
        let target_id = veil_core::metadata::generate_veil_id();
        let source_path = root.path().join(&source_id);
        let target_path = root.path().join(&target_id);
        let source = ContainerDb::create(&source_path, &source_id, "source", "pw").unwrap();
        assert!(!target_path.exists());
        std::fs::create_dir(&target_path).unwrap();
        let source_guard = LockManager::new(&source_path, "pw")
            .acquire_container(LockMode::Read)
            .unwrap();
        let manager = LockManager::new(&target_path, "pw").with_options(LockOptions {
            timeout: Some(Duration::from_millis(50)),
            cancellation: None,
        });
        copy_container_database(&source, &target_path, &target_id, "target", "pw").unwrap();
        let copied = ContainerDb::open(&target_path, "pw", Some(&target_id)).unwrap();
        assert_eq!(
            copied
                .conn
                .query_row("SELECT count(*) FROM operation_locks", [], |r| r
                    .get::<_, i64>(0))
                .unwrap(),
            0
        );
        drop(copied);
        let target_guard = manager.acquire_container(LockMode::Write).unwrap();
        let original_lock = target_guard.credentials().unwrap()[0].lock_id.clone();
        assert!(source.conn.is_autocommit());
        let target = ContainerDb::open(&target_path, "pw", Some(&target_id)).unwrap();
        assert_eq!(target.info().unwrap().0, target_id);
        assert_eq!(target.info().unwrap().1, "target");
        assert_eq!(target.root().unwrap(), source.root().unwrap());
        assert_eq!(
            target.keys().unwrap()[0].key_material,
            source.keys().unwrap()[0].key_material
        );
        let locks: Vec<String> = target
            .conn
            .prepare("SELECT lock_id FROM operation_locks")
            .unwrap()
            .query_map([], |row| row.get(0))
            .unwrap()
            .collect::<rusqlite::Result<_>>()
            .unwrap();
        assert_eq!(locks, vec![original_lock]);
        let before = std::fs::read(target_path.join(veil_core::database::CONTAINER_DB)).unwrap();
        assert!(
            copy_container_database(&source, &target_path, &target_id, "target", "pw").is_err()
        );
        assert_eq!(
            std::fs::read(target_path.join(veil_core::database::CONTAINER_DB)).unwrap(),
            before
        );
        assert!(manager.acquire_container(LockMode::Read).is_err());
        assert!(manager.acquire_container(LockMode::Write).is_err());
        target_guard.release().unwrap();
        manager
            .acquire_container(LockMode::Write)
            .unwrap()
            .release()
            .unwrap();
        source_guard.release().unwrap();
        assert_eq!(std::fs::read_dir(&target_path).unwrap().count(), 1);
    }
}
