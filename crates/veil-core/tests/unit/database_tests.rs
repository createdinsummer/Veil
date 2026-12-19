use crate::database::*;
use crate::error::VeilError;
use rusqlite::Connection as NativeConnection;
use std::cell::Cell;
use std::time::{Duration, Instant};

/// 验证重试只在 SQLite 临时繁忙（BUSY）时发生，其他错误不重放。
#[test]
/// 入参：无；由 Rust 测试运行器调用，场景数据在测试体内准备。
/// 返回值：无；正常执行至末尾表示本场景通过。
/// 注意事项：本方法仅验证注释所述场景；涉及的环境和资源按测试体中的方式初始化与清理。
/// 异常：测试准备或断言失败会 panic；场景中预期的错误由测试体捕获或核对，不作为生产错误返回。
fn retry_busy_retries_only_transient_database_busy() {
    // attempts 记录操作被执行了几次，跨闭包调用共享计数
    let attempts = Cell::new(0);
    let result = retry_busy(
        BusyRetryPolicy {
            max_retries: 2,
            deadline: Instant::now() + Duration::from_secs(1),
            retry_interval: Duration::ZERO,
        },
        || {
            attempts.set(attempts.get() + 1);
            if attempts.get() < 3 {
                // 前两次模拟 SQLITE_BUSY，第三次才成功
                Err(VeilError::Database(rusqlite::Error::SqliteFailure(
                    rusqlite::ffi::Error::new(rusqlite::ffi::SQLITE_BUSY),
                    None,
                )))
            } else {
                Ok(())
            }
        },
    );
    // 两次繁忙后第三次成功：结果 Ok 且恰好执行 3 次
    assert!(result.is_ok());
    assert_eq!(attempts.get(), 3);

    let attempts = Cell::new(0);
    let result = retry_busy(
        BusyRetryPolicy {
            max_retries: 2,
            deadline: Instant::now() + Duration::from_secs(1),
            retry_interval: Duration::ZERO,
        },
        || {
            attempts.set(attempts.get() + 1);
            // 非繁忙错误：无论重试多少次都无意义
            Err::<(), _>(VeilError::InvalidFormat("不可重试".into()))
        },
    );
    // 非繁忙错误立即返回，操作只执行 1 次
    assert!(result.is_err());
    assert_eq!(attempts.get(), 1);
}

/// 验证事务原子性：apply 失败整体回滚，且 before_commit 钩子只在提交前触发。
#[test]
/// 入参：无；由 Rust 测试运行器调用，场景数据在测试体内准备。
/// 返回值：无；正常执行至末尾表示本场景通过。
/// 异常：测试准备、业务调用或断言中的 panic 会使测试失败，不作为生产错误返回。
/// 注意事项：本方法仅验证注释所述场景；涉及的环境和资源按测试体中的方式初始化与清理。
fn batch_is_atomic_and_only_signals_when_commit_starts() {
    let mut conn = NativeConnection::open_in_memory().unwrap();
    conn.execute_batch("CREATE TABLE entries (id INTEGER PRIMARY KEY)")
        .unwrap();
    let started = Cell::new(false);
    let result = commit_batch(
        &mut conn,
        |tx| {
            tx.execute("INSERT INTO entries VALUES (1)", [])?;
            // 主键冲突：第二次插入必然失败，验证整体回滚
            tx.execute("INSERT INTO entries VALUES (1)", [])?;
            Ok(())
        },
        || started.set(true),
    );
    // apply 阶段失败：钩子不应执行，两条插入都应被回滚
    assert!(result.is_err());
    assert!(!started.get());
    assert_eq!(
        conn.query_row("SELECT count(*) FROM entries", [], |r| r.get::<_, i64>(0))
            .unwrap(),
        0
    );
    commit_batch(
        &mut conn,
        |tx| {
            tx.execute("INSERT INTO entries VALUES (1), (2)", [])?;
            Ok(())
        },
        || started.set(true),
    )
    .unwrap();
    // 成功后钩子已执行，两条记录都提交
    assert!(started.get());
    assert_eq!(
        conn.query_row("SELECT count(*) FROM entries", [], |r| r.get::<_, i64>(0))
            .unwrap(),
        2
    );
}
