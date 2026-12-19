use crate::progress::*;
use crate::protocol::{Operation, Phase};

#[test]
/// 验证文件扫描持续发现新文件时总数会上升，但已完成数量不会被重置。
/// 入参：无；由 Rust 测试运行器调用，场景数据在测试体内准备。
/// 返回值：无；正常执行至末尾表示本场景通过。
/// 异常：测试准备、业务调用或断言中的 panic 会使测试失败，不作为生产错误返回。
/// 注意事项：本方法仅验证注释所述场景；涉及的环境和资源按测试体中的方式初始化与清理。
fn discovery_increases_totals_without_resetting_completed_progress() {
    let progress = Progress::default();
    let _scope = progress.begin(Operation::Import);
    start(Some(0));
    discovered_file(10);
    file_done(false);
    assert_eq!(
        (
            progress.snapshot().completed_files,
            progress.snapshot().total_files
        ),
        (1, 1)
    );
    discovered_file(20);
    let snapshot = progress.snapshot();
    assert_eq!(
        (
            snapshot.completed_files,
            snapshot.total_files,
            snapshot.total_bytes
        ),
        (1, 2, Some(30))
    );
    assert!(!snapshot.scan_complete);
    scan_finished();
    assert!(progress.snapshot().scan_complete);
}

#[test]
/// 验证文件传输进入最终提交阶段后不再接受取消，避免结果发布被中途破坏。
/// 入参：无；由 Rust 测试运行器调用，场景数据在测试体内准备。
/// 返回值：无；正常执行至末尾表示本场景通过。
/// 异常：测试准备、业务调用或断言中的 panic 会使测试失败，不作为生产错误返回。
/// 注意事项：本方法仅验证注释所述场景；涉及的环境和资源按测试体中的方式初始化与清理。
fn cancellation_is_only_accepted_before_finalizing_a_file_transfer() {
    let progress = Progress::default();
    assert!(!progress.request_cancel());
    {
        let _scope = progress.begin(Operation::Export);
        start(Some(1));
        assert!(progress.request_cancel());
        finalizing();
        assert!(!progress.request_cancel());
    }
    {
        let _scope = progress.begin(Operation::Import);
        start(Some(1));
        finalizing();
        assert!(!progress.request_cancel());
    }
}

#[test]
/// 验证复制到暂存目标时观察到取消信号会中止复制并清理未完成内容。
/// 入参：无；由 Rust 测试运行器调用，场景数据在测试体内准备。
/// 返回值：无；正常执行至末尾表示本场景通过。
/// 异常：测试准备、业务调用或断言中的 panic 会使测试失败，不作为生产错误返回。
/// 注意事项：本方法仅验证注释所述场景；涉及的环境和资源按测试体中的方式初始化与清理。
fn cancellation_interrupts_a_staged_copy() {
    /// 取消复制测试替身：模拟输出成功后立即请求取消，验证复制器在检查点收尾。
    /// progress 为被测任务句柄，written 为模拟输出总量，不持有磁盘文件。
    struct StopWriter {
        /// 接收模拟用户取消请求的进度句柄。
        progress: Progress,
        /// 模拟目标已接受字节数，用于确认没有无限继续复制。
        written: usize,
    }
    impl std::io::Write for StopWriter {
        /// 功能：在复制取消测试中模拟用户看见首批输出后请求停止。
        /// 入参：self 为测试写入器，保存进度句柄和累计量；bytes: &[u8] 为此次模拟输出内容。
        /// 返回值：Ok(bytes.len()) 并累计 written，同时调用 request_cancel。
        /// 异常：此替身不主动返回 I/O 错误，也不校验取消请求的布尔受理结果。
        /// 注意事项：只用于测试，不真正落盘；实际复制是否响应取消由外层复制循环的检查点决定。
        fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
            self.written += bytes.len();
            self.progress.request_cancel();
            Ok(bytes.len())
        }
        /// 功能：为测试目标满足 Write 刷新接口，不执行真实磁盘刷新。
        /// 入参：self 为没有写缓冲的测试写入器。
        /// 返回值：始终 Ok(())。
        /// 异常：没有主动失败分支。
        /// 注意事项：空刷新只属于该测试替身，不能推断真实文件输出的持久化或刷新语义。
        fn flush(&mut self) -> std::io::Result<()> {
            Ok(())
        }
    }
    let progress = Progress::default();
    let _scope = progress.begin(Operation::Import);
    start(Some(2 * 1024 * 1024));
    let mut reader = std::io::Cursor::new(vec![1; 2 * 1024 * 1024]);
    let mut writer = StopWriter {
        progress,
        written: 0,
    };
    let error = copy_cancellable(&mut reader, &mut writer).unwrap_err();
    assert!(is_cancelled_io(&error));
    assert!(writer.written < 2 * 1024 * 1024);
}

#[test]
/// 验证任务进度快照可安全地从另一个线程读取。
/// 入参：无；由 Rust 测试运行器调用，场景数据在测试体内准备。
/// 返回值：无；正常执行至末尾表示本场景通过。
/// 异常：测试准备、业务调用或断言中的 panic 会使测试失败，不作为生产错误返回。
/// 注意事项：本方法仅验证注释所述场景；涉及的环境和资源按测试体中的方式初始化与清理。
fn progress_can_be_read_from_another_thread() {
    let progress = Progress::default();
    let worker = progress.clone();
    let (ready, observe) = std::sync::mpsc::channel();
    let (resume, wait) = std::sync::mpsc::channel();
    let thread = std::thread::spawn(move || {
        let _scope = worker.begin(Operation::Import);
        start(Some(10));
        advance(4);
        ready.send(()).unwrap();
        wait.recv().unwrap();
        advance(6);
        finalizing();
        worker.finish(true);
    });
    observe.recv().unwrap();
    let snapshot = progress.snapshot();
    assert_eq!(
        (
            snapshot.phase,
            snapshot.processed_bytes,
            snapshot.total_bytes
        ),
        (Phase::Processing, 4, Some(10))
    );
    resume.send(()).unwrap();
    thread.join().unwrap();
    let snapshot = progress.snapshot();
    assert_eq!(
        (snapshot.phase, snapshot.processed_bytes),
        (Phase::Completed, 10)
    );
}
