use crate::database;
use crate::database::invalidate;
use crate::database_pool::MAX_CONNECTIONS;
use crate::error::VeilError;
use std::path::Path;
use std::sync::Mutex;
use std::time::Duration;

/// 功能：为连接复用和事务清理测试创建一份可读的最小数据库夹具。
/// 入参：path: &Path 为隔离测试数据库位置；password: `Option<&str>` 为加密口令，None 使用普通库。
/// 返回值：无；建立 data(value INTEGER) 表并插入数值 1。
/// 异常：打开、建表或插入失败时 unwrap panic，使调用测试失败。
/// 注意事项：只用于新测试库，不采用 IF NOT EXISTS，不能对已初始化夹具重复执行；连接在方法结束时归还池。
fn initialized(path: &Path, password: Option<&str>) {
    let conn = database::open(path, password, true).unwrap();
    conn.execute_batch("CREATE TABLE data(value INTEGER); INSERT INTO data VALUES(1)")
        .unwrap();
}
/// 验证连接归还后仍可复用，且归还前未结束的事务会被回滚。
#[test]
/// 入参：无；由 Rust 测试运行器调用，场景数据在测试体内准备。
/// 返回值：无；正常执行至末尾表示本场景通过。
/// 异常：测试准备、业务调用或断言中的 panic 会使测试失败，不作为生产错误返回。
/// 注意事项：本方法仅验证注释所述场景；涉及的环境和资源按测试体中的方式初始化与清理。
fn returning_a_connection_preserves_it_and_rolls_back_unfinished_transactions() {
    let root = tempfile::tempdir().unwrap();
    let path = root.path().join("db");
    initialized(&path, None);
    let conn = database::open(&path, None, false).unwrap();
    // 开事务插入一行后直接丢弃连接：模拟借用者未提交/未回滚就归还
    conn.execute_batch("CREATE TEMP TABLE reused(value); BEGIN; INSERT INTO data VALUES(2)")
        .unwrap();
    // 记录底层连接指针，稍后验证复用还是同一连接
    let identity = unsafe { conn.handle() } as usize;
    drop(conn);
    let reused = database::open(&path, None, false).unwrap();
    // 归还即复用：同一底层连接，且事务已被自动回滚
    assert_eq!(unsafe { reused.handle() } as usize, identity);
    assert!(reused.is_autocommit());
    assert_eq!(
        reused
            .query_row("SELECT count(*) FROM data", [], |r| r.get::<_, i64>(0))
            .unwrap(),
        1
    );
    // 临时表仍存在：验证复用是同一连接而不是新建
    assert!(reused.execute("INSERT INTO reused VALUES(1)", []).is_ok());
    drop(reused);
    invalidate(&path);
}
/// 验证并发借用者各自拿到不同连接，且都能正常读取数据。
#[test]
/// 入参：无；由 Rust 测试运行器调用，场景数据在测试体内准备。
/// 返回值：无；正常执行至末尾表示本场景通过。
/// 异常：测试准备、业务调用或断言中的 panic 会使测试失败，不作为生产错误返回。
/// 注意事项：本方法仅验证注释所述场景；涉及的环境和资源按测试体中的方式初始化与清理。
fn concurrent_borrowers_get_distinct_connections() {
    let root = tempfile::tempdir().unwrap();
    let path = root.path().join("db");
    initialized(&path, None);
    // 4 个线程用屏障同步，尽量同时借用连接
    let barrier = std::sync::Barrier::new(4);
    let handles = Mutex::new(Vec::new());
    std::thread::scope(|scope| {
        for _ in 0..4 {
            let path = &path;
            let barrier = &barrier;
            let handles = &handles;
            scope.spawn(move || {
                let conn = database::open(path, None, false).unwrap();
                // 收集每个线程拿到的连接指针
                handles
                    .lock()
                    .unwrap()
                    .push(unsafe { conn.handle() } as usize);
                barrier.wait();
                assert_eq!(
                    conn.query_row("SELECT value FROM data", [], |r| r.get::<_, i64>(0))
                        .unwrap(),
                    1
                );
            });
        }
    });
    let handles = handles
        .into_inner()
        .unwrap()
        .into_iter()
        .collect::<std::collections::HashSet<_>>();
    // 4 个线程拿到 4 条不同连接，而不是共享一条
    assert_eq!(handles.len(), 4);
    invalidate(&path);
}
/// 验证 invalidate 后旧连接不再复用，临时表等旧状态随之消失。
#[test]
/// 入参：无；由 Rust 测试运行器调用，场景数据在测试体内准备。
/// 返回值：无；正常执行至末尾表示本场景通过。
/// 异常：测试准备、业务调用或断言中的 panic 会使测试失败，不作为生产错误返回。
/// 注意事项：本方法仅验证注释所述场景；涉及的环境和资源按测试体中的方式初始化与清理。
fn invalidation_closes_idle_connections() {
    let root = tempfile::tempdir().unwrap();
    let path = root.path().join("db");
    initialized(&path, None);
    let conn = database::open(&path, None, false).unwrap();
    // 建一张临时表证明这是"旧连接"
    conn.execute_batch("CREATE TEMP TABLE old_connection(value)")
        .unwrap();
    drop(conn);
    // 废弃池后重新借用：必须得到新连接，旧临时表不存在
    invalidate(&path);
    let conn = database::open(&path, None, false).unwrap();
    assert!(conn.prepare("SELECT * FROM old_connection").is_err());
    drop(conn);
    invalidate(&path);
}
/// 验证外部改密后，旧密码借出认证失败；换新密码可正常借用并继续改密。
#[test]
/// 入参：无；由 Rust 测试运行器调用，场景数据在测试体内准备。
/// 返回值：无；正常执行至末尾表示本场景通过。
/// 异常：测试准备、业务调用或断言中的 panic 会使测试失败，不作为生产错误返回。
/// 注意事项：本方法仅验证注释所述场景；涉及的环境和资源按测试体中的方式初始化与清理。
fn cached_connection_rejects_external_rekey_and_accepts_new_password() {
    let root = tempfile::tempdir().unwrap();
    let path = root.path().join("db");
    initialized(&path, Some("old"));
    // 先借一次建立带旧密码的池，再归还
    drop(database::open(&path, Some("old"), false).unwrap());
    // 模拟其他进程用旧密码打开后把数据库改密为 "new"
    let external =
        database::open_native(&path, Some("old"), false, database::BUSY_TIMEOUT).unwrap();
    assert_eq!(
        unsafe { rusqlite::ffi::sqlite3_rekey(external.handle(), b"new".as_ptr().cast(), 3) },
        rusqlite::ffi::SQLITE_OK
    );
    drop(external);
    // 池里缓存的旧密码连接认证失败：旧密码被拒绝，且池已失效
    assert!(matches!(
        database::open(&path, Some("old"), false),
        Err(VeilError::DecryptionError(_))
    ));
    // 新密码可用：正常借出并读到数据
    let conn = database::open(&path, Some("new"), false).unwrap();
    assert_eq!(
        conn.query_row("SELECT value FROM data", [], |r| r.get::<_, i64>(0))
            .unwrap(),
        1
    );
    // 再用原生接口改密为 "next"，验证 rekey 前后池都能正确切换
    database::rekey(&conn, "next").unwrap();
    drop(conn);
    assert!(database::open(&path, Some("new"), false).is_err());
    drop(database::open(&path, Some("next"), false).unwrap());
    invalidate(&path);
}
/// 验证某个数据库的池被占满不会拖慢其他数据库的连接创建。
#[test]
/// 入参：无；由 Rust 测试运行器调用，场景数据在测试体内准备。
/// 返回值：无；正常执行至末尾表示本场景通过。
/// 异常：测试准备、业务调用或断言中的 panic 会使测试失败，不作为生产错误返回。
/// 注意事项：本方法仅验证注释所述场景；涉及的环境和资源按测试体中的方式初始化与清理。
fn a_blocked_database_does_not_delay_other_databases() {
    let root = tempfile::tempdir().unwrap();
    let mut held = Vec::new();
    let mut paths = Vec::new();
    // 建立 8 个各自独立、且都因 EXCLUSIVE 锁无法创建新连接的数据库池
    for index in 0..8 {
        let path = root.path().join(format!("blocked-{index}"));
        initialized(&path, None);
        let conn = database::open(&path, None, false).unwrap();
        // 占住独占写锁，让该库的后台连接创建卡在等待
        conn.execute_batch("BEGIN EXCLUSIVE").unwrap();
        // 从同一个池再次借用，触发需要等待独占写锁的后台连接创建。
        assert!(database::open_with_timeout(&path, None, false, Duration::from_millis(1)).is_err());
        held.push(conn);
        paths.push(path);
    }
    let independent = root.path().join("independent");
    let result = database::open_with_timeout(&independent, None, true, Duration::from_millis(300));
    drop(held);
    assert!(result.is_ok(), "独立数据库不能被其他数据库的连接创建阻塞");
    drop(result);
    for path in paths {
        invalidate(&path);
    }
    invalidate(&independent);
}
/// 验证池满时借出失败表现为 SQLite BUSY 语义，供上层统一重试。
#[test]
/// 入参：无；由 Rust 测试运行器调用，场景数据在测试体内准备。
/// 返回值：无；正常执行至末尾表示本场景通过。
/// 异常：测试准备、业务调用或断言中的 panic 会使测试失败，不作为生产错误返回。
/// 注意事项：本方法仅验证注释所述场景；涉及的环境和资源按测试体中的方式初始化与清理。
fn pool_contention_preserves_sqlite_busy_retry_semantics() {
    let root = tempfile::tempdir().unwrap();
    let path = root.path().join("db");
    initialized(&path, None);
    // 借满 MAX_CONNECTIONS 条连接并全部持有，让池无法再借出
    let held = (0..MAX_CONNECTIONS)
        .map(|_| database::open(&path, None, false).unwrap())
        .collect::<Vec<_>>();
    assert!(matches!(
        database::open_with_timeout(&path, None, false, Duration::from_millis(5)),
        Err(VeilError::Database(error))
            if matches!(error.sqlite_error_code(), Some(rusqlite::ErrorCode::DatabaseBusy | rusqlite::ErrorCode::DatabaseLocked))
    ));
    // 归还后可正常借用
    drop(held);
    assert!(database::open(&path, None, false).is_ok());
    invalidate(&path);
}
/// 验证复用连接会恢复连接级约束，且不支持的日志模式会被拒绝。
#[test]
/// 入参：无；由 Rust 测试运行器调用，场景数据在测试体内准备。
/// 返回值：无；正常执行至末尾表示本场景通过。
/// 异常：测试准备、业务调用或断言中的 panic 会使测试失败，不作为生产错误返回。
/// 注意事项：本方法仅验证注释所述场景；涉及的环境和资源按测试体中的方式初始化与清理。
fn reused_connections_restore_constraints_and_reject_unsupported_journal_mode() {
    let root = tempfile::tempdir().unwrap();
    let path = root.path().join("db");
    initialized(&path, None);
    let conn = database::open(&path, None, false).unwrap();
    // 上一个借用者故意关掉外键、打开约束跳过：模拟被改乱的连接
    conn.execute_batch("PRAGMA foreign_keys=OFF; PRAGMA ignore_check_constraints=ON")
        .unwrap();
    drop(conn);
    let conn = database::open(&path, None, false).unwrap();
    // 复用后约束被统一恢复
    assert_eq!(
        conn.query_row("PRAGMA foreign_keys", [], |r| r.get::<_, i64>(0))
            .unwrap(),
        1
    );
    assert_eq!(
        conn.query_row("PRAGMA ignore_check_constraints", [], |r| r
            .get::<_, i64>(0))
            .unwrap(),
        0
    );
    // 把日志模式改成 WAL：下一次借用必须被拒绝
    conn.query_row("PRAGMA journal_mode=WAL", [], |r| r.get::<_, String>(0))
        .unwrap();
    drop(conn);
    assert!(matches!(
        database::open(&path, None, false),
        Err(VeilError::InvalidFormat(_))
    ));
    invalidate(&path);
}
/// 验证数据库文件被替换后，池不会复用指向旧文件的文件描述符。
#[test]
/// 入参：无；由 Rust 测试运行器调用，场景数据在测试体内准备。
/// 返回值：无；正常执行至末尾表示本场景通过。
/// 异常：测试准备、业务调用或断言中的 panic 会使测试失败，不作为生产错误返回。
/// 注意事项：本方法仅验证注释所述场景；涉及的环境和资源按测试体中的方式初始化与清理。
fn replacement_database_does_not_reuse_an_old_file_descriptor() {
    let root = tempfile::tempdir().unwrap();
    let path = root.path().join("db");
    initialized(&path, None);
    // 借一次建立池后归还，池里留有空闲连接
    drop(database::open(&path, None, false).unwrap());
    // 把旧文件改名并新建同名文件：模拟"删除后重新创建"的替换
    std::fs::rename(&path, root.path().join("old-db")).unwrap();
    let raw = database::open_native(&path, None, true, database::BUSY_TIMEOUT).unwrap();
    raw.execute_batch("CREATE TABLE data(value); INSERT INTO data VALUES(2)")
        .unwrap();
    drop(raw);
    // 因文件身份变化，键不同：借用必须落到新文件，读到的是新数据 2
    let conn = database::open(&path, None, false).unwrap();
    assert_eq!(
        conn.query_row("SELECT value FROM data", [], |r| r.get::<_, i64>(0))
            .unwrap(),
        2
    );
    drop(conn);
    invalidate(&path);
}
