use super::*;
use crate::session::container_view;
use veil_core::metadata::MetaData;

impl VeilService {
    pub(crate) fn fixture(session: Arc<Session>) -> Self {
        let pool = SessionPool::default();
        let token = pool.insert(session, Duration::ZERO).unwrap();
        pool.get(&token).unwrap()
    }
}

#[test]
fn clients_share_workers_but_keep_separate_tasks_and_sessions() {
    let root = tempfile::tempdir().unwrap();
    let pool = SessionPool::default();
    let meta = MetaData::new("shared".into());
    let issue = || {
        let view = container_view(root.path(), &meta);
        let session = Session::unlocked(
            root.path().to_owned(),
            meta.clone(),
            Zeroizing::new("test".into()),
            None,
        );
        pool.publish((session, view)).unwrap().0
    };
    let a = issue();
    let b = issue();
    let first = pool.get(&a).unwrap();
    let second = pool.get(&b).unwrap();
    assert!(Arc::ptr_eq(&first.resources, &second.resources));
    assert!(Arc::ptr_eq(&first.resources, &pool.client().resources));
    assert!(!Arc::ptr_eq(&first.tasks, &second.tasks));
    assert_eq!(pool.registry.active().len(), 1);
    assert!(matches!(
        pool.client().with_session(|_| Ok(())),
        Err(ServiceError::NotOpen)
    ));

    // 任务运行期间可关闭自己的令牌，已借出的会话继续有效。
    first
        .with_session(|session| {
            assert!(pool.registry.entries.try_write().is_ok());
            pool.remove(&a)?;
            assert_eq!(session.id(), meta.veil_id);
            assert!(matches!(
                first.with_session(|_| Ok(())),
                Err(ServiceError::NotOpen)
            ));
            second.with_session(|other| {
                assert!(!std::ptr::eq(session, other));
                assert_eq!(other.id(), session.id());
                Ok(())
            })
        })
        .unwrap();
    assert!(matches!(pool.get(&a), Err(ServiceError::NotOpen)));
    pool.remove(&b).unwrap();
    assert!(pool.registry.active().is_empty());
}

/// 同一令牌反复借用会话时，旧版本不能覆盖新内容，备份也不能覆盖已有文件。
#[test]
fn session_preserves_version_conflicts() {
    use crate::veil_ops::AddFileSpec;
    #[cfg(debug_assertions)]
    veil_core::kdf::enable_fast_test_kdf();
    let root = tempfile::TempDir::new().unwrap();
    let pool = SessionPool::default();
    let (token, _) = pool
        .create_in_parent(
            root.path().display().to_string(),
            "test".into(),
            "password".into(),
        )
        .unwrap();
    let service = pool.get(&token).unwrap();
    let source = root.path().join("source.txt");
    std::fs::write(&source, b"one").unwrap();
    let add = |files: &[AddFileSpec]| {
        service.with_session(|s| Ok(s.manager().add_files(files, &s.keys.database)?))
    };
    let files = [AddFileSpec::new(&source, "source.txt")];
    add(&files).unwrap();
    let output = root.path().join("export.txt");
    let version = service
        .with_session(|s| {
            Ok(s.manager()
                .extract_file_with_version("source.txt", &output, &s.keys.database)?)
        })
        .unwrap();
    std::fs::write(&source, b"two").unwrap();
    add(&files).unwrap();
    let stale = [AddFileSpec::new(&source, "source.txt").with_base_version(version)];
    assert!(matches!(
        add(&stale),
        Err(ServiceError::Core(
            veil_core::error::VeilError::VersionConflict(_)
        ))
    ));
    let package = root.path().join("existing.veil");
    std::fs::write(&package, b"existing").unwrap();
    assert!(crate::package::pack::execute(&service, package.display().to_string()).is_err());
    assert_eq!(std::fs::read(package).unwrap(), b"existing");
}

#[test]
fn expired_session_is_dropped_without_requests_and_other_tokens_stay_live() {
    let root = tempfile::tempdir().unwrap();
    let pool = SessionPool::default();
    let meta = MetaData::new("expiry".into());
    let session = || {
        Session::unlocked(
            root.path().to_owned(),
            meta.clone(),
            Zeroizing::new("test".into()),
            None,
        )
    };
    let other = pool.insert(session(), Duration::from_secs(60)).unwrap();
    let short = session();
    let weak = Arc::downgrade(&short);
    let token = pool.insert(short, Duration::from_millis(150)).unwrap();
    let handle = pool.get(&token).unwrap();
    assert!(!handle.session_ended());
    // 不触发任何会话查找，确认池会主动删除且旧分发句柄不持有密钥。
    let stop = Instant::now() + Duration::from_secs(5);
    while weak.strong_count() > 0 && Instant::now() < stop {
        std::thread::sleep(Duration::from_millis(10));
    }
    assert_eq!(weak.strong_count(), 0);
    assert_eq!(pool.registry.entries.read().unwrap().len(), 1);
    assert!(matches!(pool.lookup(&token), Err(ServiceError::NotOpen)));
    assert!(matches!(
        handle.with_session(|_| Ok(())),
        Err(ServiceError::NotOpen)
    ));
    assert!(handle.session_ended());
    assert!(!pool.get(&other).unwrap().session_ended());
    assert!(!pool.client().session_ended());
}

// 只改变截止时间，不唤醒清理线程，便于覆盖请求和定时清理之间的边界。
fn reach_deadline(pool: &SessionPool, key: Key) {
    let mut entries = pool.registry.entries.write().unwrap();
    let binding = entries.get_mut(&key).unwrap();
    binding.idle.as_mut().unwrap().deadline = Instant::now();
}

#[test]
fn expired_binding_is_rejected_before_collection() {
    let root = tempfile::tempdir().unwrap();
    let pool = SessionPool::default();
    let session = Session::unlocked(
        root.path().to_owned(),
        MetaData::new("expired".into()),
        Zeroizing::new("test".into()),
        None,
    );
    let token = pool.insert(session, Duration::from_secs(60)).unwrap();
    let service = pool.get(&token).unwrap();
    reach_deadline(&pool, service.session_key.unwrap());
    assert!(matches!(
        pool.lookup_and_renew(&token),
        Err(ServiceError::NotOpen)
    ));
    assert!(matches!(
        service.with_file_session(|_, _| Ok(())),
        Err(ServiceError::NotOpen)
    ));
    assert!(matches!(pool.lookup(&token), Err(ServiceError::NotOpen)));
    assert!(matches!(
        service.with_session(|_| Ok(())),
        Err(ServiceError::NotOpen)
    ));
    assert!(pool.registry.active().is_empty());
}

#[test]
fn only_foreground_lookup_renews_its_token_and_borrowing_does_not() {
    let root = tempfile::tempdir().unwrap();
    let pool = SessionPool::default();
    let meta = MetaData::new("activity".into());
    let interval = Duration::from_secs(60);
    let issue = || {
        let session = Session::unlocked(
            root.path().to_owned(),
            meta.clone(),
            Zeroizing::new("test".into()),
            None,
        );
        let token = pool.insert(session, interval).unwrap();
        let service = pool.get(&token).unwrap();
        (token, service)
    };
    let (a, first) = issue();
    let (_, second) = issue();
    let key = first.session_key.unwrap();
    let deadline = |key| {
        pool.registry.entries.read().unwrap()[&key]
            .idle
            .as_ref()
            .unwrap()
            .deadline
    };
    let other = second.session_key.unwrap();
    let untouched = deadline(other);
    let before = deadline(key);
    first.with_session(|_| Ok(())).unwrap();
    assert!(pool.lookup(&a).is_ok());
    assert_eq!(deadline(key), before);

    let (active, _) = pool.lookup_and_renew(&a).unwrap();
    let renewed = deadline(key);
    assert!(renewed > before);
    assert_eq!(active.session_key, first.session_key);
    assert_eq!(deadline(other), untouched);
    let result = active.with_session::<()>(|_| {
        first.with_session(|_| Ok(()))?;
        assert_eq!(deadline(key), renewed);
        // 即使借用尚未结束，普通请求越过截止时间也不保活。
        reach_deadline(&pool, key);
        assert!(first.session_ended());
        Err(ServiceError::InvalidInput("test"))
    });
    assert!(matches!(result, Err(ServiceError::InvalidInput(_))));
    assert!(pool.lookup_and_renew(&a).is_err());
    assert_eq!(deadline(other), untouched);
}

#[test]
fn file_checkpoints_are_throttled_and_cannot_restore_revoked_sessions() {
    let root = tempfile::tempdir().unwrap();
    let pool = SessionPool::default();
    let session = Session::unlocked(
        root.path().to_owned(),
        MetaData::new("activity".into()),
        Zeroizing::new("test".into()),
        None,
    );
    let token = pool.insert(session, Duration::from_secs(60)).unwrap();
    let service = pool.get(&token).unwrap();
    let key = service.session_key.unwrap();
    let state = || {
        let entries = pool.registry.entries.read().unwrap();
        let idle = entries[&key].idle.as_ref().unwrap();
        (idle.deadline, idle.transfers)
    };
    let before = state().0;
    let result = service.with_file_session::<()>(|_, transfer| {
        transfer.checkpoint();
        assert_eq!(state(), (before, 1));
        reach_deadline(&pool, key);
        assert!(!service.session_ended());
        transfer.renewal.as_mut().unwrap().next = Instant::now();
        transfer.checkpoint();
        let after = state();
        assert!(after.0 > before);
        transfer.checkpoint();
        assert_eq!(state(), after);
        reach_deadline(&pool, key);
        Err(ServiceError::InvalidInput("test"))
    });
    assert!(result.is_err());
    assert!(state().0 > Instant::now());
    assert_eq!(state().1, 0);
    service
        .with_file_session(|_, transfer| {
            pool.remove(&token)?;
            transfer.renewal.as_mut().unwrap().next = Instant::now();
            transfer.checkpoint();
            assert!(service.session_ended());
            Ok(())
        })
        .unwrap();
    assert!(pool.lookup_and_renew(&token).is_err());
}

#[test]
fn reaper_skips_blocked_file_io_without_renewing_and_resumes_afterwards() {
    let root = tempfile::tempdir().unwrap();
    let pool = SessionPool::default();
    let meta = MetaData::new("blocked".into());
    let issue = || {
        let session = Session::unlocked(
            root.path().to_owned(),
            meta.clone(),
            Zeroizing::new("test".into()),
            None,
        );
        let weak = Arc::downgrade(&session);
        (
            pool.insert(session, Duration::from_millis(250)).unwrap(),
            weak,
        )
    };
    let wait_for_removal = |weak: &Weak<Session>| {
        let stop = Instant::now() + Duration::from_secs(5);
        while weak.strong_count() > 0 && Instant::now() < stop {
            std::thread::sleep(Duration::from_millis(10));
        }
        assert_eq!(weak.strong_count(), 0);
    };
    let (token, current) = issue();
    let service = pool.get(&token).unwrap();
    let key = service.session_key.unwrap();
    let deadline = || {
        pool.registry.entries.read().unwrap()[&key]
            .idle
            .as_ref()
            .unwrap()
            .deadline
    };
    let original = deadline();
    service
        .with_file_session(|_, _| {
            // 模拟阻塞在单次 I/O 的任务，没有任何检查点。另一个令牌被移除表明清理已运行。
            let (_, other) = issue();
            wait_for_removal(&other);
            assert!(Instant::now() >= original);
            assert_eq!(deadline(), original);
            assert!(!service.session_ended());
            Ok(())
        })
        .unwrap();
    assert!(deadline() > original);
    wait_for_removal(&current);
}
