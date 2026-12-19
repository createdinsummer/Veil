//! 监听推送（listen_batches）的单元测试：数量阈值、时间阈值、关闭尾批、
//! 取消不调消费回调、多监听器每条消息只投一次。

use crate::queue::*;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};
use std::{
    cell::Cell,
    sync::atomic::{AtomicUsize, Ordering},
};

/// 功能：为攒批监听测试提供可控制的数量和时间阈值。
/// 入参：count: usize 为累计业务权重阈值；interval: Duration 为首项进入尾批后的等待阈值。
/// 返回值：BatchPolicy，原样保存两个参数。
/// 异常：构造不返回错误；count=0 会在真正调用 listen_batches 时断言失败。
/// 注意事项：仅组装测试数据，不开始计时或监听，不约束回调执行和线程调度的实际延迟。
fn policy(count: usize, interval: Duration) -> BatchPolicy {
    BatchPolicy { count, interval }
}
/// 验证数量阈值触发推送、回调可在锁外反向入队。
#[test]
/// 入参：无；由 Rust 测试运行器调用，场景数据在测试体内准备。
/// 返回值：无；正常执行至末尾表示本场景通过。
/// 异常：测试准备、业务调用或断言中的 panic 会使测试失败，不作为生产错误返回。
/// 注意事项：本方法仅验证注释所述场景；涉及的环境和资源按测试体中的方式初始化与清理。
fn queue_pushes_count_batch_across_capacity_and_callback_can_enqueue() {
    let (sender, receiver) = BoundedQueue::new(2).split();
    let delivered = Cell::new(false);
    std::thread::scope(|scope| {
        let producer = sender.clone();
        scope.spawn(move || {
            for value in 0..4 {
                producer.send(value).unwrap();
            }
        });
        receiver
            .listen_batches(
                policy(4, Duration::from_secs(5)),
                |_| 1,
                |state| {
                    let mut control = ListenControl::new(4, state.closed);
                    control.finish = delivered.get();
                    Ok::<_, ()>(control)
                },
                |batch| {
                    assert_eq!(batch, vec![0, 1, 2, 3]);
                    sender.send(99).unwrap();
                    delivered.set(true);
                    Ok(())
                },
            )
            .unwrap();
    });
    assert_eq!(receiver.try_recv().unwrap(), 99);
}
/// 验证生产者仍存活时按时间阈值推送尾批。
#[test]
/// 入参：无；由 Rust 测试运行器调用，场景数据在测试体内准备。
/// 返回值：无；正常执行至末尾表示本场景通过。
/// 异常：测试准备、业务调用或断言中的 panic 会使测试失败，不作为生产错误返回。
/// 注意事项：本方法仅验证注释所述场景；涉及的环境和资源按测试体中的方式初始化与清理。
fn queue_pushes_on_time_while_producer_remains_open() {
    let (sender, receiver) = UnboundedQueue::new().split();
    sender.send(1).unwrap();
    let delivered = Cell::new(false);
    let start = Instant::now();
    receiver
        .listen_batches(
            policy(8, Duration::from_millis(20)),
            |_| 1,
            |state| {
                assert!(!state.closed);
                let mut control = ListenControl::new(8, false);
                control.finish = delivered.get();
                Ok::<_, ()>(control)
            },
            |batch| {
                assert!(start.elapsed() >= Duration::from_millis(20));
                assert_eq!(batch, vec![1]);
                delivered.set(true);
                Ok(())
            },
        )
        .unwrap();
}
/// 验证队列关闭时立即推送尾批，不等时间阈值。
#[test]
/// 入参：无；由 Rust 测试运行器调用，场景数据在测试体内准备。
/// 返回值：无；正常执行至末尾表示本场景通过。
/// 异常：测试准备、业务调用或断言中的 panic 会使测试失败，不作为生产错误返回。
/// 注意事项：本方法仅验证注释所述场景；涉及的环境和资源按测试体中的方式初始化与清理。
fn queue_closure_pushes_tail_without_waiting_for_time_threshold() {
    let (sender, receiver) = UnboundedQueue::new().split();
    sender.send_batch(vec![1, 2]).unwrap();
    drop(sender);
    let mut batches = Vec::new();
    receiver
        .listen_batches(
            policy(8, Duration::from_secs(60)),
            |_| 1,
            |state| Ok::<_, ()>(ListenControl::new(8, state.closed)),
            |batch| {
                batches.push(batch);
                Ok(())
            },
        )
        .unwrap();
    assert_eq!(batches, vec![vec![1, 2]]);
}
/// 验证监听被取消时，已取走但未推送的消息随尾批析构释放，
/// 且不再调用消费回调。
#[test]
/// 入参：无；由 Rust 测试运行器调用，场景数据在测试体内准备。
/// 返回值：无；正常执行至末尾表示本场景通过。
/// 异常：测试准备、业务调用或断言中的 panic 会使测试失败，不作为生产错误返回。
/// 注意事项：本方法仅验证注释所述场景；涉及的环境和资源按测试体中的方式初始化与清理。
fn cancelling_listener_drops_pending_resources_without_calling_consumer() {
    /// 析构计数测试消息；元组中的 Arc 指向所有消息共享的释放次数，
    /// 用于验证最后消费者离开或监听收尾时，未处理资源也被逐一释放。
    struct Resource(Arc<AtomicUsize>);
    impl Drop for Resource {
        /// 功能：在监听失败/取消测试中统计未交付尾批消息是否已被释放。
        /// 入参：self 为持有共享原子计数器的测试消息，一份实例对应一个待释放资源。
        /// 返回值：无；计数器用 SeqCst 加一。
        /// 异常：不返回业务错误或执行磁盘操作。
        /// 注意事项：计数用于验证资源所有权清理，并不意味着该消息已经被业务消费者成功处理。
        fn drop(&mut self) {
            self.0.fetch_add(1, Ordering::SeqCst);
        }
    }
    let dropped = Arc::new(AtomicUsize::new(0));
    let (sender, receiver) = UnboundedQueue::new().split();
    sender
        .send(Resource(dropped.clone()))
        .unwrap_or_else(|_| panic!("入队失败"));
    let result = receiver.listen_batches(
        policy(8, Duration::from_secs(60)),
        |_| 1,
        |state| {
            if state.pending_weight > 0 {
                Err("cancelled")
            } else {
                Ok(ListenControl::new(8, false))
            }
        },
        |_| panic!("取消后不能调用消费回调"),
    );
    assert_eq!(result, Err("cancelled"));
    assert_eq!(dropped.load(Ordering::SeqCst), 1);
}
/// 验证多个监听器共享同一队列时，每条消息只投递给其中一个监听器。
#[test]
/// 入参：无；由 Rust 测试运行器调用，场景数据在测试体内准备。
/// 返回值：无；正常执行至末尾表示本场景通过。
/// 异常：测试准备、业务调用或断言中的 panic 会使测试失败，不作为生产错误返回。
/// 注意事项：本方法仅验证注释所述场景；涉及的环境和资源按测试体中的方式初始化与清理。
fn multiple_listeners_deliver_each_message_once() {
    let (sender, receiver) = BoundedQueue::new(2).split();
    let output = Mutex::new(Vec::new());
    std::thread::scope(|scope| {
        for _ in 0..2 {
            let receiver = receiver.clone();
            let output = &output;
            scope.spawn(move || {
                receiver
                    .listen_batches(
                        policy(3, Duration::from_millis(20)),
                        |_| 1,
                        |state| Ok::<_, ()>(ListenControl::new(3, state.closed)),
                        |batch| {
                            output.lock().unwrap().extend(batch);
                            Ok(())
                        },
                    )
                    .unwrap()
            });
        }
        for value in 0..21 {
            sender.send(value).unwrap();
        }
        drop(sender);
    });
    let mut output = output.into_inner().unwrap();
    output.sort();
    assert_eq!(output, (0..21).collect::<Vec<_>>());
}
