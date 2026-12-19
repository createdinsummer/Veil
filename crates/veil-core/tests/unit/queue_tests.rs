//! 队列核心行为的单元测试：接口一致性、FIFO、容量等待、关闭排空、
//! 批量原子性、取消与超时、多生产者/多消费者并发等。

use crate::queue::*;
use std::sync::{Arc, mpsc};
use std::time::Duration;
use std::{
    collections::HashSet,
    sync::atomic::{AtomicBool, AtomicUsize, Ordering},
    thread,
};

/// 验证有界与无界队列都满足统一 Queue 接口的存取语义。
#[test]
/// 入参：无；由 Rust 测试运行器调用，场景数据在测试体内准备。
/// 返回值：无；正常执行至末尾表示本场景通过。
/// 异常：测试准备、业务调用或断言中的 panic 会使测试失败，不作为生产错误返回。
/// 注意事项：本方法仅验证注释所述场景；涉及的环境和资源按测试体中的方式初始化与清理。
fn queue_extension_interface_supports_both_current_implementations() {
    let queues: Vec<Box<dyn Queue<u8>>> = vec![
        Box::new(BoundedQueue::new(4)),
        Box::new(UnboundedQueue::new()),
    ];
    for (queue, capacity) in queues.into_iter().zip([Some(4), None]) {
        assert_eq!(queue.capacity(), capacity);
        queue.send(7).unwrap();
        queue.send_batch(vec![7, 2]).unwrap();
        queue.try_send(8).unwrap();
        assert_eq!(queue.len(), 4);
        let mut values = queue.try_recv_batch(2).unwrap();
        values.push(queue.recv().unwrap());
        values.extend(queue.recv_batch(2).unwrap());
        values.sort_unstable();
        assert_eq!(values, vec![2, 7, 7, 8]);
        queue.try_send_batch(vec![4, 5]).unwrap();
        assert!(queue.try_recv().is_ok());
        assert!(queue.try_recv().is_ok());
        assert!(queue.is_empty());
        queue.close();
        assert!(queue.is_closed());
        assert_eq!(queue.send(9), Err(SendError::Closed(9)));
        assert_eq!(queue.recv(), Err(RecvError::Closed));
    }
}

#[test]
/// 验证无界队列能完整接收超过固定容量的批次。
/// 入参：无；由 Rust 测试运行器调用，场景数据在测试体内准备。
/// 返回值：无；正常执行至末尾表示本场景通过。
/// 异常：测试准备、业务调用或断言中的 panic 会使测试失败，不作为生产错误返回。
/// 注意事项：本方法仅验证注释所述场景；涉及的环境和资源按测试体中的方式初始化与清理。
fn unbounded_queue_accepts_large_batches_without_a_capacity_limit() {
    let queue = UnboundedQueue::new();
    assert_eq!(queue.capacity(), None);
    queue.send_batch((0..20_000).collect()).unwrap();
    queue.send(7).unwrap();
    queue.try_send(7).unwrap();
    assert_eq!(queue.len(), 20_002);
    assert_eq!(
        queue.try_recv_batch(20_000).unwrap(),
        (0..20_000).collect::<Vec<_>>()
    );
    // 主动投递相同内容仍是两条消息，不会自动合并。
    assert_eq!(queue.recv_batch(10).unwrap(), vec![7, 7]);
    assert!(queue.is_empty());
    let (sender, receiver) = queue.split();
    assert_eq!(sender.capacity(), None);
    assert_eq!(receiver.capacity(), None);
    assert_eq!(sender.try_send_batch_partial(vec![9, 2, 5]), Ok(vec![]));
    assert_eq!(receiver.recv_batch(3).unwrap(), vec![9, 2, 5]);
    assert!(sender.send_timeout(1, Duration::ZERO).is_ok());
    assert!(
        sender
            .send_batch_timeout(vec![2, 3], Duration::ZERO)
            .is_ok()
    );
    assert_eq!(receiver.recv_batch(3).unwrap(), vec![1, 2, 3]);
    assert!(UnboundedQueue::<u8>::default().is_empty());
}

#[test]
/// 验证阻塞消费者收到首条消息后立即返回，不会为了凑满批次继续等待。
/// 入参：无；由 Rust 测试运行器调用，场景数据在测试体内准备。
/// 异常：测试准备、业务调用或断言中的 panic 会使测试失败，不作为生产错误返回。
/// 注意事项：本方法仅验证注释所述场景；涉及的环境和资源按测试体中的方式初始化与清理。
fn unbounded_consumers_wait_for_messages_and_do_not_wait_to_fill_a_batch() {
    let (sender, receiver) = UnboundedQueue::new().split();
    let (done, observed) = mpsc::channel();
    let worker = thread::spawn(move || done.send(receiver.recv_batch(10)).unwrap());
    assert!(observed.recv_timeout(Duration::from_millis(20)).is_err());
    sender.send_batch(vec![5, 8]).unwrap();
    assert_eq!(
        observed.recv_timeout(Duration::from_secs(1)).unwrap(),
        Ok(vec![5, 8])
    );
    worker.join().unwrap();
    assert!(sender.is_closed());
}

#[test]
/// 验证无界队列仍遵守等待超时和调用方取消条件。
/// 入参：无；由 Rust 测试运行器调用，场景数据在测试体内准备。
/// 返回值：无；正常执行至末尾表示本场景通过。
/// 异常：测试准备、业务调用或断言中的 panic 会使测试失败，不作为生产错误返回。
/// 注意事项：本方法仅验证注释所述场景；涉及的环境和资源按测试体中的方式初始化与清理。
fn unbounded_waits_preserve_timeout_and_cancellation_semantics() {
    let (sender, receiver) = UnboundedQueue::new().split();
    assert_eq!(receiver.try_recv(), Err(RecvError::Empty));
    assert_eq!(
        receiver.recv_timeout(Duration::from_millis(5)),
        Err(RecvError::Timeout)
    );
    assert_eq!(
        receiver.recv_batch_timeout(4, Duration::from_millis(5)),
        Err(RecvError::Timeout)
    );
    assert_eq!(sender.send_with(1, || true), Err(SendError::Cancelled(1)));
    assert_eq!(
        sender.send_batch_with(vec![1, 2], || true),
        Err(SendError::Cancelled(vec![1, 2]))
    );
    assert!(receiver.is_empty());
    sender.send_batch(vec![3, 4]).unwrap();
    assert_eq!(
        receiver.recv_batch_with(4, || true),
        Err(RecvError::Cancelled)
    );
    assert_eq!(receiver.len(), 2);
    assert_eq!(receiver.recv_batch(4).unwrap(), vec![3, 4]);
    let cancelled = Arc::new(AtomicBool::new(false));
    let token = Arc::clone(&cancelled);
    let consumer = receiver.clone();
    let (done, observed) = mpsc::channel();
    let worker = thread::spawn(move || {
        done.send(consumer.recv_with(|| token.load(Ordering::Acquire)))
            .unwrap()
    });
    assert!(observed.recv_timeout(Duration::from_millis(20)).is_err());
    cancelled.store(true, Ordering::Release);
    assert_eq!(
        observed.recv_timeout(Duration::from_secs(1)).unwrap(),
        Err(RecvError::Cancelled)
    );
    worker.join().unwrap();
    assert!(!sender.is_closed());
}

#[test]
/// 验证关闭后剩余消息可排空，最后一个生产者释放时队列自动关闭。
/// 入参：无；由 Rust 测试运行器调用，场景数据在测试体内准备。
/// 返回值：无；正常执行至末尾表示本场景通过。
/// 异常：测试准备、业务调用或断言中的 panic 会使测试失败，不作为生产错误返回。
/// 注意事项：本方法仅验证注释所述场景；涉及的环境和资源按测试体中的方式初始化与清理。
fn unbounded_close_drains_messages_and_last_producer_closes_the_queue() {
    let queue = UnboundedQueue::new();
    queue.send_batch(vec![1, 2, 3]).unwrap();
    queue.close();
    assert!(queue.is_closed());
    assert_eq!(queue.send(4), Err(SendError::Closed(4)));
    assert_eq!(
        queue.try_send_batch(vec![4, 5]),
        Err(SendError::Closed(vec![4, 5]))
    );
    assert_eq!(queue.recv_batch(2).unwrap(), vec![1, 2]);
    assert_eq!(queue.recv().unwrap(), 3);
    assert_eq!(queue.recv_batch(2), Err(RecvError::Closed));
    let (sender, receiver) = UnboundedQueue::new().split();
    let other = sender.clone();
    sender.send(7).unwrap();
    drop(sender);
    assert!(!receiver.is_closed());
    drop(other);
    assert!(receiver.is_closed());
    assert_eq!(receiver.recv(), Ok(7));
    assert_eq!(receiver.recv(), Err(RecvError::Closed));
    let (sender, receiver) = UnboundedQueue::<u8>::new().split();
    let worker = thread::spawn(move || receiver.recv());
    sender.close();
    assert_eq!(worker.join().unwrap(), Err(RecvError::Closed));
}

#[test]
/// 验证最后一个消费者离开后，未读消息资源会被释放。
/// 入参：无；由 Rust 测试运行器调用，场景数据在测试体内准备。
/// 返回值：无；正常执行至末尾表示本场景通过。
/// 异常：测试准备、业务调用或断言中的 panic 会使测试失败，不作为生产错误返回。
/// 注意事项：本方法仅验证注释所述场景；涉及的环境和资源按测试体中的方式初始化与清理。
fn unbounded_last_consumer_releases_unread_resources() {
    /// 析构计数测试消息；元组中的 Arc 指向所有消息共享的释放次数，
    /// 用于验证最后消费者离开或监听收尾时，未处理资源也被逐一释放。
    struct Resource(Arc<AtomicUsize>);
    impl Drop for Resource {
        /// 功能：在无界队列释放测试中确认每个未读资源最终被销毁。
        /// 入参：self 为持有共享原子计数器的测试资源，每个实例代表一条待释放消息。
        /// 返回值：无，计数器 Relaxed 加一。
        /// 异常：不执行外部回调或 I/O，没有业务错误返回。
        /// 注意事项：仅验证析构数量；测试同步后读取结果，不用此计数定义消息处理成功。
        fn drop(&mut self) {
            self.0.fetch_add(1, Ordering::Relaxed);
        }
    }
    let dropped = Arc::new(AtomicUsize::new(0));
    let (sender, receiver) = UnboundedQueue::new().split();
    assert!(
        sender
            .send_batch((0..1000).map(|_| Resource(Arc::clone(&dropped))).collect())
            .is_ok()
    );
    assert_eq!(dropped.load(Ordering::Relaxed), 0);
    drop(receiver);
    assert_eq!(dropped.load(Ordering::Relaxed), 1000);
    assert_eq!(sender.len(), 0);
    assert!(sender.is_closed());
}

#[test]
/// 验证多个生产者和消费者并发使用无界队列时，每条消息恰好被一个消费者取走。
/// 入参：无；由 Rust 测试运行器调用，场景数据在测试体内准备。
/// 返回值：无；正常执行至末尾表示本场景通过。
/// 异常：测试准备、业务调用或断言中的 panic 会使测试失败，不作为生产错误返回。
/// 注意事项：本方法仅验证注释所述场景；涉及的环境和资源按测试体中的方式初始化与清理。
fn unbounded_multiple_producers_and_consumers_take_each_message_once() {
    let (sender, receiver) = UnboundedQueue::new().split();
    let start = Arc::new(std::sync::Barrier::new(8));
    let values = thread::scope(|scope| {
        for producer in 0..4 {
            let sender = sender.clone();
            let start = Arc::clone(&start);
            scope.spawn(move || {
                start.wait();
                for batch in 0..100 {
                    sender
                        .send_batch(
                            (0..5)
                                .map(|offset| producer * 500 + batch * 5 + offset)
                                .collect(),
                        )
                        .unwrap();
                }
            });
        }
        drop(sender);
        let mut consumers = Vec::new();
        for _ in 0..4 {
            let receiver = receiver.clone();
            let start = Arc::clone(&start);
            consumers.push(scope.spawn(move || {
                start.wait();
                let mut values = Vec::new();
                while let Ok(batch) = receiver.recv_batch(11) {
                    values.extend(batch);
                }
                values
            }));
        }
        drop(receiver);
        consumers
            .into_iter()
            .flat_map(|worker| worker.join().unwrap())
            .collect::<Vec<_>>()
    });
    assert_eq!(values.len(), 2000);
    assert_eq!(
        values.into_iter().collect::<HashSet<_>>(),
        (0..2000).collect()
    );
}

#[test]
/// 验证有界队列满时普通发送会等待空位，不覆盖队列中已有消息。
/// 入参：无；由 Rust 测试运行器调用，场景数据在测试体内准备。
/// 返回值：无；正常执行至末尾表示本场景通过。
/// 异常：测试准备、业务调用或断言中的 panic 会使测试失败，不作为生产错误返回。
/// 注意事项：本方法仅验证注释所述场景；涉及的环境和资源按测试体中的方式初始化与清理。
fn ordinary_queue_defaults_to_waiting_without_overwriting_messages() {
    let queue = Arc::new(BoundedQueue::new(2));
    queue.send_batch(vec![1, 2]).unwrap();
    let producer = Arc::clone(&queue);
    let (done, observed) = mpsc::channel();
    let worker = thread::spawn(move || {
        producer.send(3).unwrap();
        done.send(()).unwrap();
    });
    assert!(observed.recv_timeout(Duration::from_millis(20)).is_err());
    let mut values = vec![queue.recv().unwrap()];
    observed.recv_timeout(Duration::from_secs(1)).unwrap();
    queue.close();
    values.extend(queue.recv_batch(10).unwrap());
    values.sort_unstable();
    assert_eq!(values, vec![1, 2, 3]);
    assert_eq!(queue.recv(), Err(RecvError::Closed));
    worker.join().unwrap();
}

#[test]
/// 验证释放一个空位可唤醒单条发送者，但不满足容量的整批仍继续等待。
/// 入参：无；由 Rust 测试运行器调用，场景数据在测试体内准备。
/// 返回值：无；正常执行至末尾表示本场景通过。
/// 异常：测试准备、业务调用或断言中的 panic 会使测试失败，不作为生产错误返回。
/// 注意事项：本方法仅验证注释所述场景；涉及的环境和资源按测试体中的方式初始化与清理。
fn a_free_slot_can_wake_single_producers_while_larger_batches_still_wait() {
    let (sender, receiver) = BoundedQueue::new(2).split();
    sender.send_batch(vec![0, 1]).unwrap();
    let large = sender.clone();
    let (large_done, large_observed) = mpsc::channel();
    let large_worker = thread::spawn(move || {
        large.send_batch(vec![2, 3]).unwrap();
        large_done.send(()).unwrap();
    });
    let (small_done, small_observed) = mpsc::channel();
    let small_worker = thread::spawn(move || {
        sender.send(4).unwrap();
        small_done.send(()).unwrap();
    });
    assert!(
        small_observed
            .recv_timeout(Duration::from_millis(20))
            .is_err()
    );
    let mut values = vec![receiver.recv().unwrap()];
    small_observed.recv_timeout(Duration::from_secs(1)).unwrap();
    values.extend(receiver.recv_batch(2).unwrap());
    large_observed.recv_timeout(Duration::from_secs(1)).unwrap();
    values.extend(receiver.recv_batch(2).unwrap());
    values.sort_unstable();
    assert_eq!(values, vec![0, 1, 2, 3, 4]);
    large_worker.join().unwrap();
    small_worker.join().unwrap();
}

#[test]
/// 验证整批消息按输入索引顺序入队，并保持先进先出。
/// 入参：无；由 Rust 测试运行器调用，场景数据在测试体内准备。
/// 返回值：无；正常执行至末尾表示本场景通过。
/// 异常：测试准备、业务调用或断言中的 panic 会使测试失败，不作为生产错误返回。
/// 注意事项：本方法仅验证注释所述场景；涉及的环境和资源按测试体中的方式初始化与清理。
fn batch_index_zero_is_first_in_and_first_out() {
    let (sender, receiver) = BoundedQueue::new(8).split();
    sender.send(0).unwrap();
    sender.send_batch(vec![70, 10, 50]).unwrap();
    sender.send(90).unwrap();
    assert_eq!(receiver.try_recv_batch(3).unwrap(), vec![0, 70, 10]);
    assert_eq!(receiver.recv().unwrap(), 50);
    assert_eq!(
        receiver.recv_batch_timeout(8, Duration::ZERO).unwrap(),
        vec![90]
    );
    assert_eq!(receiver.try_recv_batch(8), Err(RecvError::Empty));
}

#[test]
/// 验证部分入队返回未放入的有序后缀，之后可再次完整投递。
/// 入参：无；由 Rust 测试运行器调用，场景数据在测试体内准备。
/// 异常：测试准备、业务调用或断言中的 panic 会使测试失败，不作为生产错误返回。
/// 注意事项：本方法仅验证注释所述场景；涉及的环境和资源按测试体中的方式初始化与清理。
fn partial_batch_returns_an_ordered_suffix() {
    let queue = BoundedQueue::new(4);
    queue.try_send(0).unwrap();
    let remaining = queue.try_send_batch_partial(vec![1, 2, 3, 4, 5]).unwrap();
    assert_eq!(remaining, vec![4, 5]);
    assert_eq!(queue.len(), 4);
    assert_eq!(
        queue.try_send_batch_partial(vec![6, 7]),
        Err(SendError::Full(vec![6, 7]))
    );
    assert_eq!(queue.try_recv_batch(10).unwrap(), vec![0, 1, 2, 3]);
    queue.try_send(9).unwrap();
    queue.try_send_batch(remaining).unwrap();
    assert_eq!(queue.try_recv_batch(10).unwrap(), vec![9, 4, 5]);
}

#[test]
/// 验证整批失败时原批次全部退回，已在队列的消息不受影响。
/// 入参：无；由 Rust 测试运行器调用，场景数据在测试体内准备。
/// 返回值：无；正常执行至末尾表示本场景通过。
/// 异常：测试准备、业务调用或断言中的 panic 会使测试失败，不作为生产错误返回。
/// 注意事项：本方法仅验证注释所述场景；涉及的环境和资源按测试体中的方式初始化与清理。
fn whole_batch_failure_preserves_every_item_and_existing_queue_contents() {
    let (sender, receiver) = BoundedQueue::new(2).split();
    sender.send(0).unwrap();
    assert_eq!(
        sender.try_send_batch(vec![1, 2]),
        Err(SendError::Full(vec![1, 2]))
    );
    assert_eq!(
        sender.send_batch(vec![1, 2, 3]),
        Err(SendError::TooLarge(vec![1, 2, 3]))
    );
    assert_eq!(
        sender.send_batch_timeout(vec![1, 2], Duration::from_millis(5)),
        Err(SendError::Timeout(vec![1, 2]))
    );
    assert_eq!(
        sender.send_batch_with(vec![1, 2], || true),
        Err(SendError::Cancelled(vec![1, 2]))
    );
    assert_eq!(receiver.len(), 1);
    assert_eq!(receiver.recv_batch(10).unwrap(), vec![0]);
}

#[test]
/// 验证阻塞式整批发送会等待足够容量，而不是拆开批次逐条入队。
/// 入参：无；由 Rust 测试运行器调用，场景数据在测试体内准备。
/// 返回值：无；正常执行至末尾表示本场景通过。
/// 异常：测试准备、业务调用或断言中的 panic 会使测试失败，不作为生产错误返回。
/// 注意事项：本方法仅验证注释所述场景；涉及的环境和资源按测试体中的方式初始化与清理。
fn whole_batch_waits_for_enough_capacity() {
    let (sender, receiver) = BoundedQueue::new(3).split();
    sender.send_batch(vec![0, 1]).unwrap();
    let (done, observed) = mpsc::channel();
    let producer = thread::spawn(move || {
        sender.send_batch(vec![2, 3]).unwrap();
        done.send(()).unwrap();
    });
    assert!(observed.recv_timeout(Duration::from_millis(20)).is_err());
    assert_eq!(receiver.recv().unwrap(), 0);
    observed.recv_timeout(Duration::from_secs(1)).unwrap();
    assert_eq!(receiver.recv_batch(10).unwrap(), vec![1, 2, 3]);
    producer.join().unwrap();
}

#[test]
/// 验证批量接收等待首条消息即可返回，不为凑满上限延迟消费。
/// 入参：无；由 Rust 测试运行器调用，场景数据在测试体内准备。
/// 异常：测试准备、业务调用或断言中的 panic 会使测试失败，不作为生产错误返回。
/// 注意事项：本方法仅验证注释所述场景；涉及的环境和资源按测试体中的方式初始化与清理。
fn batch_receive_waits_for_first_item_without_waiting_to_fill_the_batch() {
    let (sender, receiver) = BoundedQueue::new(3).split();
    let worker = thread::spawn(move || receiver.recv_batch(10));
    sender.send_batch(vec![10, 11]).unwrap();
    assert_eq!(worker.join().unwrap().unwrap(), vec![10, 11]);
}

#[test]
/// 验证批量等待同时遵循取消、关闭后排空和结束状态语义。
/// 入参：无；由 Rust 测试运行器调用，场景数据在测试体内准备。
/// 返回值：无；正常执行至末尾表示本场景通过。
/// 异常：测试准备、业务调用或断言中的 panic 会使测试失败，不作为生产错误返回。
/// 注意事项：本方法仅验证注释所述场景；涉及的环境和资源按测试体中的方式初始化与清理。
fn batch_waits_support_cancellation_close_and_drain() {
    let (sender, receiver) = BoundedQueue::new(2).split();
    sender.send(0).unwrap();
    let cancelled = Arc::new(AtomicBool::new(false));
    let token = Arc::clone(&cancelled);
    let producer = sender.clone();
    let (done, observed) = mpsc::channel();
    let worker = thread::spawn(move || {
        done.send(producer.send_batch_with(vec![1, 2], || token.load(Ordering::Acquire)))
            .unwrap()
    });
    assert!(observed.recv_timeout(Duration::from_millis(20)).is_err());
    cancelled.store(true, Ordering::Release);
    assert_eq!(
        observed.recv_timeout(Duration::from_secs(1)).unwrap(),
        Err(SendError::Cancelled(vec![1, 2]))
    );
    worker.join().unwrap();
    assert_eq!(
        receiver.recv_batch_with(2, || true),
        Err(RecvError::Cancelled)
    );
    sender.close();
    assert_eq!(
        sender.send_batch(vec![1, 2]),
        Err(SendError::Closed(vec![1, 2]))
    );
    assert_eq!(receiver.recv_batch(2).unwrap(), vec![0]);
    assert_eq!(receiver.recv_batch(2), Err(RecvError::Closed));
    let (sender, receiver) = BoundedQueue::<u8>::new(2).split();
    let token = Arc::new(AtomicBool::new(false));
    let check = Arc::clone(&token);
    let (done, observed) = mpsc::channel();
    let worker = thread::spawn(move || {
        done.send(receiver.recv_batch_with(2, || check.load(Ordering::Acquire)))
            .unwrap()
    });
    assert!(observed.recv_timeout(Duration::from_millis(20)).is_err());
    token.store(true, Ordering::Release);
    assert_eq!(
        observed.recv_timeout(Duration::from_secs(1)).unwrap(),
        Err(RecvError::Cancelled)
    );
    worker.join().unwrap();
    assert!(sender.is_closed());
}

#[test]
/// 验证空批次与零条读取请求不改变队列状态。
/// 入参：无；由 Rust 测试运行器调用，场景数据在测试体内准备。
/// 返回值：无；正常执行至末尾表示本场景通过。
/// 异常：测试准备、业务调用或断言中的 panic 会使测试失败，不作为生产错误返回。
/// 注意事项：本方法仅验证注释所述场景；涉及的环境和资源按测试体中的方式初始化与清理。
fn empty_batch_and_zero_receive_limit_are_no_ops() {
    let (sender, receiver) = BoundedQueue::<u8>::new(1).split();
    sender.close();
    assert_eq!(sender.send_batch_with(vec![], || true), Ok(()));
    assert_eq!(sender.try_send_batch_partial(vec![]), Ok(vec![]));
    assert_eq!(receiver.recv_batch_with(0, || true), Ok(vec![]));
    assert_eq!(receiver.try_recv_batch(0), Ok(vec![]));
}

#[test]
/// 验证多个生产者并发提交时，一个原子批次内部不会与其他批次交错。
/// 入参：无；由 Rust 测试运行器调用，场景数据在测试体内准备。
/// 返回值：无；正常执行至末尾表示本场景通过。
/// 异常：测试准备、业务调用或断言中的 panic 会使测试失败，不作为生产错误返回。
/// 注意事项：本方法仅验证注释所述场景；涉及的环境和资源按测试体中的方式初始化与清理。
fn concurrent_producers_cannot_interleave_inside_an_atomic_batch() {
    let (sender, receiver) = BoundedQueue::new(12).split();
    let values = thread::scope(|scope| {
        for producer in 0..4 {
            let sender = sender.clone();
            scope.spawn(move || {
                for batch in 0..100 {
                    sender
                        .send_batch((0..3).map(|index| (producer, batch, index)).collect())
                        .unwrap();
                }
            });
        }
        let singles = sender.clone();
        scope.spawn(move || {
            for batch in 0..100 {
                singles.send((4, batch, 0)).unwrap();
            }
        });
        drop(sender);
        let mut all = Vec::new();
        while let Ok(batch) = receiver.recv_batch(5) {
            all.extend(batch);
        }
        all
    });
    let mut index = 0;
    while index < values.len() {
        let (producer, batch, offset) = values[index];
        assert_eq!(offset, 0);
        if producer == 4 {
            index += 1;
        } else {
            assert_eq!(
                &values[index..index + 3],
                &[
                    (producer, batch, 0),
                    (producer, batch, 1),
                    (producer, batch, 2)
                ]
            );
            index += 3;
        }
    }
    assert_eq!(values.len(), 1300);
    assert_eq!(values.into_iter().collect::<HashSet<_>>().len(), 1300);
}

#[test]
/// 验证多个消费者取到互不重叠的 FIFO 前缀，不会重复消费或乱序。
/// 入参：无；由 Rust 测试运行器调用，场景数据在测试体内准备。
/// 返回值：无；正常执行至末尾表示本场景通过。
/// 异常：测试准备、业务调用或断言中的 panic 会使测试失败，不作为生产错误返回。
/// 注意事项：本方法仅验证注释所述场景；涉及的环境和资源按测试体中的方式初始化与清理。
fn concurrent_batch_consumers_return_ordered_disjoint_prefixes() {
    let (sender, receiver) = BoundedQueue::new(20).split();
    let batches = thread::scope(|scope| {
        scope.spawn(move || {
            for start in (0..2000).step_by(4) {
                sender.send_batch((start..start + 4).collect()).unwrap();
            }
        });
        let mut consumers = Vec::new();
        for _ in 0..4 {
            let receiver = receiver.clone();
            consumers.push(scope.spawn(move || {
                let mut batches = Vec::new();
                while let Ok(batch) = receiver.recv_batch(7) {
                    batches.push(batch);
                }
                batches
            }));
        }
        drop(receiver);
        consumers
            .into_iter()
            .flat_map(|worker| worker.join().unwrap())
            .collect::<Vec<_>>()
    });
    for batch in &batches {
        assert!(batch.windows(2).all(|pair| pair[0] + 1 == pair[1]));
    }
    let values = batches.into_iter().flatten().collect::<Vec<_>>();
    assert_eq!(values.len(), 2000);
    assert_eq!(
        values.into_iter().collect::<HashSet<_>>(),
        (0..2000).collect()
    );
}

#[test]
/// 验证容量、FIFO 和零超时失败都保留消息所有权，不丢任务。
/// 入参：无；由 Rust 测试运行器调用，场景数据在测试体内准备。
/// 返回值：无；正常执行至末尾表示本场景通过。
/// 异常：测试准备、业务调用或断言中的 panic 会使测试失败，不作为生产错误返回。
/// 注意事项：本方法仅验证注释所述场景；涉及的环境和资源按测试体中的方式初始化与清理。
fn capacity_fifo_and_zero_timeout_preserve_ownership() {
    let queue = BoundedQueue::new(2);
    assert_eq!(queue.capacity(), 2);
    let (sender, receiver) = queue.split();
    sender.send("first".to_owned()).unwrap();
    sender.send("second".to_owned()).unwrap();
    assert_eq!(sender.len(), 2);
    assert_eq!(
        sender.try_send("third".into()),
        Err(SendError::Full("third".into()))
    );
    assert_eq!(
        sender.send_timeout("timed".into(), Duration::ZERO),
        Err(SendError::Timeout("timed".into()))
    );
    assert_eq!(receiver.recv().unwrap(), "first");
    assert_eq!(receiver.recv().unwrap(), "second");
    assert!(receiver.is_empty());
    assert_eq!(receiver.try_recv(), Err(RecvError::Empty));
    assert_eq!(
        receiver.recv_timeout(Duration::ZERO),
        Err(RecvError::Timeout)
    );
}

#[test]
/// 验证正等待时限到达后解除阻塞，未成功投递的消息仍交还调用方。
/// 入参：无；由 Rust 测试运行器调用，场景数据在测试体内准备。
/// 返回值：无；正常执行至末尾表示本场景通过。
/// 异常：测试准备、业务调用或断言中的 panic 会使测试失败，不作为生产错误返回。
/// 注意事项：本方法仅验证注释所述场景；涉及的环境和资源按测试体中的方式初始化与清理。
fn positive_timeouts_release_waiters_without_losing_tasks() {
    let (sender, receiver) = BoundedQueue::new(1).split();
    sender.send(1).unwrap();
    assert_eq!(
        sender.send_timeout_with(2, Duration::from_millis(5), || sender.is_closed()),
        Err(SendError::Timeout(2))
    );
    assert_eq!(receiver.recv().unwrap(), 1);
    assert_eq!(
        receiver.recv_timeout_with(Duration::from_millis(5), || receiver.is_closed()),
        Err(RecvError::Timeout)
    );
    sender.send(3).unwrap();
    assert_eq!(receiver.recv().unwrap(), 3);
}

#[test]
/// 验证队列满时生产者等待，消费者取走消息后生产者继续提交。
/// 入参：无；由 Rust 测试运行器调用，场景数据在测试体内准备。
/// 返回值：无；正常执行至末尾表示本场景通过。
/// 异常：测试准备、业务调用或断言中的 panic 会使测试失败，不作为生产错误返回。
/// 注意事项：本方法仅验证注释所述场景；涉及的环境和资源按测试体中的方式初始化与清理。
fn full_queue_waits_until_a_consumer_releases_capacity() {
    let (sender, receiver) = BoundedQueue::new(1).split();
    sender.send(1).unwrap();
    let (done, observed) = mpsc::channel();
    let producer = thread::spawn(move || {
        sender.send(2).unwrap();
        done.send(()).unwrap();
    });
    assert!(observed.recv_timeout(Duration::from_millis(20)).is_err());
    assert_eq!(receiver.recv().unwrap(), 1);
    observed.recv_timeout(Duration::from_secs(1)).unwrap();
    assert_eq!(receiver.recv().unwrap(), 2);
    assert_eq!(receiver.recv(), Err(RecvError::Closed));
    producer.join().unwrap();
}

#[test]
/// 验证取消只结束本次等待，不关闭队列也不丢弃已有消息。
/// 入参：无；由 Rust 测试运行器调用，场景数据在测试体内准备。
/// 返回值：无；正常执行至末尾表示本场景通过。
/// 异常：测试准备、业务调用或断言中的 panic 会使测试失败，不作为生产错误返回。
/// 注意事项：本方法仅验证注释所述场景；涉及的环境和资源按测试体中的方式初始化与清理。
fn cancelling_waits_does_not_close_the_queue_or_discard_pending_items() {
    let (sender, receiver) = BoundedQueue::new(1).split();
    sender.send(1).unwrap();
    let cancelled = Arc::new(AtomicBool::new(false));
    let token = Arc::clone(&cancelled);
    let producer = sender.clone();
    let (done, observed) = mpsc::channel();
    let worker = thread::spawn(move || {
        done.send(producer.send_with(2, || token.load(Ordering::Acquire)))
            .unwrap()
    });
    assert!(observed.recv_timeout(Duration::from_millis(20)).is_err());
    cancelled.store(true, Ordering::Release);
    assert_eq!(
        observed.recv_timeout(Duration::from_secs(1)).unwrap(),
        Err(SendError::Cancelled(2))
    );
    worker.join().unwrap();
    assert_eq!(receiver.recv().unwrap(), 1);
    assert!(!sender.is_closed());
    let consumer = receiver.clone();
    let token = Arc::new(AtomicBool::new(false));
    let check = Arc::clone(&token);
    let (done, observed) = mpsc::channel();
    let worker = thread::spawn(move || {
        done.send(consumer.recv_with(|| check.load(Ordering::Acquire)))
            .unwrap()
    });
    assert!(observed.recv_timeout(Duration::from_millis(20)).is_err());
    token.store(true, Ordering::Release);
    assert_eq!(
        observed.recv_timeout(Duration::from_secs(1)).unwrap(),
        Err(RecvError::Cancelled)
    );
    worker.join().unwrap();
    sender.send(3).unwrap();
    assert_eq!(receiver.recv().unwrap(), 3);
}

#[test]
/// 验证显式关闭会唤醒等待中的生产者，并允许消费者先取完余量。
/// 入参：无；由 Rust 测试运行器调用，场景数据在测试体内准备。
/// 返回值：无；正常执行至末尾表示本场景通过。
/// 异常：测试准备、业务调用或断言中的 panic 会使测试失败，不作为生产错误返回。
/// 注意事项：本方法仅验证注释所述场景；涉及的环境和资源按测试体中的方式初始化与清理。
fn explicit_close_wakes_producers_and_drains_before_reporting_closed() {
    let (sender, receiver) = BoundedQueue::new(1).split();
    sender.send(1).unwrap();
    let producer = sender.clone();
    let (done, observed) = mpsc::channel();
    let worker = thread::spawn(move || done.send(producer.send(2)).unwrap());
    receiver.close();
    assert_eq!(
        observed.recv_timeout(Duration::from_secs(1)).unwrap(),
        Err(SendError::Closed(2))
    );
    assert!(sender.is_closed());
    assert_eq!(receiver.recv().unwrap(), 1);
    assert_eq!(receiver.recv(), Err(RecvError::Closed));
    worker.join().unwrap();
    let (sender, receiver) = BoundedQueue::<u8>::new(1).split();
    let worker = thread::spawn(move || receiver.recv());
    sender.close();
    assert_eq!(worker.join().unwrap(), Err(RecvError::Closed));
}

#[test]
/// 验证最后一个消费者离开时，未读任务在队列锁外析构，避免回调访问队列造成死锁。
/// 入参：无；由 Rust 测试运行器调用，场景数据在测试体内准备。
/// 返回值：无；正常执行至末尾表示本场景通过。
/// 异常：测试准备、业务调用或断言中的 panic 会使测试失败，不作为生产错误返回。
/// 注意事项：本方法仅验证注释所述场景；涉及的环境和资源按测试体中的方式初始化与清理。
fn last_receiver_releases_tasks_outside_the_queue_lock() {
    /// 队列锁重入测试消息：元组保存一次性析构回调，析构后取走并执行。
    /// 回调再次查询队列，以确认消息是在状态锁外释放，避免死锁。
    struct Task(Option<Box<dyn FnOnce() + Send>>);
    impl Drop for Task {
        /// 功能：执行测试消息携带的析构回调，验证队列丢弃未读消息时已释放内部状态锁。
        /// 入参：self 为包裹 `Option<Box<dyn FnOnce() + Send>>` 的测试消息，具体回调由用例设置。
        /// 返回值：无；take 取出回调并最多执行一次，已为空时无操作。
        /// 异常：回调的 panic 原样传播，队列测试不在此吞掉断言失败。
        /// 注意事项：回调会再次访问队列以探测锁位置，因此生产代码必须在锁外释放消息资源。
        fn drop(&mut self) {
            if let Some(action) = self.0.take() {
                action();
            }
        }
    }
    let (sender, receiver) = BoundedQueue::new(1).split();
    let observer = sender.clone();
    let dropped = Arc::new(AtomicUsize::new(0));
    let count = Arc::clone(&dropped);
    assert!(
        sender
            .send(Task(Some(Box::new(move || {
                assert!(observer.is_closed());
                assert_eq!(observer.len(), 0);
                count.fetch_add(1, Ordering::Relaxed);
            }))))
            .is_ok()
    );
    drop(receiver);
    assert_eq!(dropped.load(Ordering::Relaxed), 1);
    assert!(sender.is_closed());
    assert!(matches!(
        sender.try_send(Task(None)),
        Err(SendError::Closed(_))
    ));
}

#[test]
/// 验证克隆生产端与消费端共同工作时每条任务仍只交付一次。
/// 入参：无；由 Rust 测试运行器调用，场景数据在测试体内准备。
/// 返回值：无；正常执行至末尾表示本场景通过。
/// 异常：测试准备、业务调用或断言中的 panic 会使测试失败，不作为生产错误返回。
/// 注意事项：本方法仅验证注释所述场景；涉及的环境和资源按测试体中的方式初始化与清理。
fn cloned_producers_and_consumers_deliver_each_task_once() {
    let (sender, receiver) = BoundedQueue::new(8).split();
    let all = thread::scope(|scope| {
        for producer in 0..4 {
            let sender = sender.clone();
            scope.spawn(move || {
                for index in 0..500 {
                    sender.send(producer * 500 + index).unwrap();
                }
            });
        }
        drop(sender);
        let mut consumers = Vec::new();
        for _ in 0..4 {
            let receiver = receiver.clone();
            consumers.push(scope.spawn(move || {
                let mut values = Vec::new();
                while let Ok(value) = receiver.recv() {
                    values.push(value);
                }
                values
            }));
        }
        drop(receiver);
        consumers
            .into_iter()
            .flat_map(|worker| worker.join().unwrap())
            .collect::<Vec<_>>()
    });
    assert_eq!(all.len(), 2000);
    assert_eq!(all.into_iter().collect::<HashSet<_>>(), (0..2000).collect());
}

#[test]
/// 验证取消回调可以查询队列状态而不会因内部持锁产生自锁。
/// 入参：无；由 Rust 测试运行器调用，场景数据在测试体内准备。
/// 返回值：无；正常执行至末尾表示本场景通过。
/// 异常：测试准备、业务调用或断言中的 panic 会使测试失败，不作为生产错误返回。
/// 注意事项：本方法仅验证注释所述场景；涉及的环境和资源按测试体中的方式初始化与清理。
fn cancellation_callbacks_can_inspect_the_queue() {
    let (sender, receiver) = BoundedQueue::new(1).split();
    assert!(sender.send_with(1, || sender.is_closed()).is_ok());
    assert_eq!(receiver.recv_with(|| receiver.is_closed()), Ok(1));
}
