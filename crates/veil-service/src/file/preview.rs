//! 受限预览先校验类型及 16 MiB 上限再排他发布。外部打开采用单文件导出语义，两者都不占用进度。

use crate::error::Result as CoreResult;
use crate::file_ops;
use crate::session::file_kind;
use crate::storage::{
    invalid,
    locks::{self, LockMode},
};
use crate::veil_ops::VeilManager;
use crate::{ServiceError, VeilService};

/// 受限预览，临时文件与目标在同一目录。失败不覆盖原文件，成功返回读取稳定性标记。
pub fn execute(service: &VeilService, name: &str, destination: &str) -> Result<bool, ServiceError> {
    service.run_session("PreviewSessionFile", |session| {
        write_preview(session, name, destination)
    })
}
fn write_preview(
    session: &crate::session::Session,
    name: &str,
    destination: &str,
) -> Result<bool, ServiceError> {
    use std::io::Write;
    let (bytes, unstable) = preview_file(session, name)?;

    let bytes = zeroize::Zeroizing::new(bytes);
    let path = std::path::Path::new(destination);
    let parent = path
        .parent()
        .ok_or(ServiceError::InvalidInput("请选择预览位置"))?;
    let failure = |source| ServiceError::Io {
        operation: "写入临时预览",
        source,
    };
    let mut file = tempfile::NamedTempFile::new_in(parent).map_err(failure)?;
    file.write_all(&bytes).map_err(failure)?;
    file.persist_noclobber(path).map_err(|e| failure(e.error))?;

    Ok(unstable)
}

/// 仅供兼容原生内存预览及受限文件预览。HTTP 不允许返回文件字节。
pub(crate) fn memory(service: &VeilService, name: &str) -> Result<(Vec<u8>, bool), ServiceError> {
    service.run_session("PreviewSessionFile", |session| preview_file(session, name))
}

/// 导出给外部应用打开，保留导出的锁和禁止覆盖规则，不限制文件类型或预览大小。
pub fn export(service: &VeilService, name: &str, destination: &str) -> Result<bool, ServiceError> {
    service.run_session("ExportPreview", |session| {
        super::export::export_file(session, name, destination)
    })
}

/// 按扩展名白名单及大小上限读取会话文件明文，供客户端预览。
/// 入参：name（&str）为容器文件逻辑路径。
/// 返回值：(`Vec<u8>`, bool)，后项为unstable（普通只读标记），不是截断；当前底层ReadOnly成功通常为true。
/// 异常：扩展名不支持、未解锁、超过16MiB、认证/读取/密码等错误返回ServiceError。
/// 注意事项：超过限制直接拒绝，绝不截断；解密时借用请求已取得的会话，锁定不强制终止此读取。明文Vec不自动零化。
fn preview_file(
    session: &crate::session::Session,
    name: &str,
) -> Result<(Vec<u8>, bool), ServiceError> {
    if file_kind(name).1.is_none() {
        return Err(ServiceError::InvalidInput("暂不支持预览此文件类型"));
    }

    let manager = session.manager();
    Ok(manager.read_file_bytes_with_status(
        name,
        session.keys.database.as_str(),
        16 * 1024 * 1024,
    )?)
}

impl VeilManager {
    /// 在预览大小限制内解密文件到内存。
    /// 入参：name 为内部文件路径；password 为容器密码；limit（u64）为允许的明文字节上限，等于上限允许读取。
    /// 返回值：`Vec<u8>`为完整认证后的明文字节，空文件可为空。
    /// 异常：超过限制、源/密码/密钥/认证/读取/取消等错误传播。
    /// 注意事项：采用ReadOnly标记，不阻止并发写入，且本包装丢弃unstable提示；返回Vec不自动零化，调用方负责敏感明文生命周期。
    pub fn read_file_bytes(&self, name: &str, password: &str, limit: u64) -> CoreResult<Vec<u8>> {
        self.read_file_bytes_with_status(name, password, limit)
            .map(|(bytes, _)| bytes)
    }
    /// 为预览解密完整字节，并明确提示未持稳定内容租约。
    /// 入参：name 为容器内部文件路径；password 为密码；limit（u64）为明文长度上限。
    /// 返回值：(`Vec<u8>`, bool)，bool在发现ReadOnly标记时为true；当前申请ReadOnly，因此正常读取为true。
    /// 异常：超限、文件/密钥/密码/认证/数据库/取消等错误传播；size缺失可panic，按长度分配还受进程可用内存限制。
    /// 注意事项：ReadOnly无数据库租约行，读后validate对此类标记不检查实际文件引用/期限，不能承诺返回仍是当前版本；明文Vec不零化。
    pub fn read_file_bytes_with_status(
        &self,
        name: &str,
        password: &str,
        limit: u64,
    ) -> CoreResult<(Vec<u8>, bool)> {
        let execution = crate::ExecutionService::global()?;
        let _scope = execution.enter_task("预览文件");
        let (db, node, guard, key) = self.read_locked(name, password, LockMode::ReadOnly)?;
        let unstable = guard
            .credentials()?
            .iter()
            .any(|credential| credential.is_read_only());
        if node.size.unwrap() > limit {
            return Err(invalid("文件超过预览大小限制"));
        }
        let mut bytes = Vec::with_capacity(node.size.unwrap() as usize);
        file_ops::decrypt_file_to_writer(
            &self.veil_dir.join(node.cipher()?),
            &mut bytes,
            &key,
            &node.nonce()?,
            node.size.unwrap(),
        )?;
        for c in guard.credentials()? {
            locks::validate(&db.conn, &c, Some(LockMode::ReadOnly))?;
        }
        Ok((bytes, unstable))
    }
}

#[cfg(test)]
mod session_tests {
    use super::*;
    use crate::{ServiceRequest, ServiceResponse, session::Session};
    use zeroize::Zeroizing;
    #[test]
    fn preview_enforces_type_size_and_exclusive_publication() {
        let (root, manager, service, source) = crate::session::stream_import_fixture();
        let output = root.path().join("preview");
        let destination = output.to_str().unwrap();
        // 无扩展名的真实文件不能走受限预览，外部打开仍可导出。
        assert!(matches!(
            execute(&service, "file", destination),
            Err(ServiceError::InvalidInput(_))
        ));
        assert!(!output.exists());
        export(&service, "file", destination).unwrap();
        assert_eq!(std::fs::read(&output).unwrap(), b"original");
        let limit = 16 * 1024 * 1024;
        for size in [limit, limit + 1] {
            std::fs::File::create(&source)
                .unwrap()
                .set_len(size)
                .unwrap();
            manager
                .add_files(
                    &[crate::veil_ops::AddFileSpec::new(&source, "a.txt")],
                    "password",
                )
                .unwrap();
            if size == limit {
                assert!(execute(&service, "a.txt", destination).is_err());
                assert_eq!(std::fs::read(&output).unwrap(), b"original");
                std::fs::remove_file(&output).unwrap();
                assert!(execute(&service, "a.txt", destination).unwrap());
                assert_eq!(output.metadata().unwrap().len(), limit);
                std::fs::remove_file(&output).unwrap();
            } else {
                assert!(execute(&service, "a.txt", destination).is_err());
                assert!(!output.exists());
            }
        }
    }

    #[test]
    /// 验证普通预览读取可与共享写操作共存，导出则按写入保护范围申请权限。
    /// 入参：无；由 Rust 测试运行器调用，场景数据在测试体内准备。
    /// 返回值：无；正常执行至末尾表示本场景通过。
    /// 异常：测试准备、业务调用或断言中的 panic 会使测试失败，不作为生产错误返回。
    /// 注意事项：本方法仅验证注释所述场景；涉及的环境和资源按测试体中的方式初始化与清理。
    fn preview_can_read_during_shared_write_and_export_uses_shared_write() {
        #[cfg(debug_assertions)]
        veil_core::kdf::enable_fast_test_kdf();
        let root = tempfile::tempdir().unwrap();
        let manager = VeilManager::new(root.path().join("container"));
        manager.init_veil("test", "password").unwrap();
        let source = root.path().join("source");
        std::fs::write(&source, b"content").unwrap();
        manager
            .add_files(
                &[crate::veil_ops::AddFileSpec::new(&source, "file.txt")],
                "password",
            )
            .unwrap();
        let db = crate::storage::container::ContainerDb::open(&manager.veil_dir, "password", None)
            .unwrap();
        let file = db.resolve("file.txt").unwrap().unwrap().id;
        drop(db);
        let app = VeilService::default();
        app.set_fixture(Session::unlocked(
            manager.veil_dir.clone(),
            manager.read_meta("password").unwrap(),
            Zeroizing::new("password".into()),
            None,
        ));
        let guard = crate::storage::locks::LockManager::new(&manager.veil_dir, "password")
            .acquire(&[file], crate::storage::locks::LockMode::SharedWrite)
            .unwrap();
        assert!(
            matches!(app.execute(ServiceRequest::PreviewSessionFile { name: "file.txt".into() }).unwrap(), ServiceResponse::PreviewUnstable(bytes) if bytes == b"content")
        );
        let db = crate::storage::container::ContainerDb::open(&manager.veil_dir, "password", None)
            .unwrap();
        let count: i64 = db
            .conn
            .query_row("SELECT count(*) FROM operation_locks", [], |row| row.get(0))
            .unwrap();
        assert_eq!(count, 1);
        drop(db);
        drop(guard);
        assert!(matches!(
            app.execute(ServiceRequest::ExportSessionFile {
                name: "file.txt".into(),
                destination: root.path().join("out").to_string_lossy().into_owned()
            })
            .unwrap(),
            ServiceResponse::Done
        ));
    }
}
