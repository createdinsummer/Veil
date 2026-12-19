//! 文件作用：通过真实 TCP 连接验证第一版本机协议，不直接调用 HTTP 处理函数。
//! 所属模块：端到端验收。测试进程独占临时应用目录，不读写用户工作区。
//! 核心清单：请求边界、跨实例认证、进度推送、路径导入导出、冲突决议与协作取消。

use serde_json::{Value, json};
use std::{
    net::TcpStream,
    thread,
    time::{Duration, Instant},
};
use veil_protocol::{MAX_REQUEST_BYTES, params::*};

mod common;
use common::*;

/// 等待流式导入产生首批冲突，验证长请求未堵塞控制通道。
/// 入参：server 为运行中实例；返回值：含令牌与目标的冲突批次。
/// 异常：超时即取消任务并使测试失败；注意事项：等待期间不替用户提交决定。
fn wait_conflict(server: &Client) -> Value {
    let until = Instant::now() + Duration::from_secs(10);
    loop {
        let batch = data(server, TRANSFER_CONFLICTS, json!({"direction":"import"}));
        if !batch.is_null() {
            return batch;
        }
        if Instant::now() > until {
            let _ = post(server, TRANSFER_CANCEL, json!({}));
            panic!("等待导入冲突超时");
        }
        thread::sleep(Duration::from_millis(20));
    }
}

/// 验证认证、入参、长任务交互、跨会话隔离以及端口回收。
/// 入参：无；返回值：无；异常：任一断言失败即测试失败。
/// 注意事项：应用目录为进程级一次性设置；此测试二进制只在此处配置，所有数据位于临时目录。
#[test]
fn http_and_websocket_workflow() {
    let root = tempfile::tempdir().unwrap();
    veil_service::storage::app::configure_app_data_dir(root.path().join("app")).unwrap();
    #[cfg(debug_assertions)]
    veil_core::kdf::enable_fast_test_kdf();
    let mut server = Client::start();
    let other = Client::start();
    assert!(server.address().ip().is_loopback());
    assert_eq!(server.token().len(), 64);
    assert!(server.token() != other.token());
    let auth = format!("Authorization: Bearer {}\r\n", server.token());
    assert_eq!(send(&server, "POST /v1/space/list", "", "{}").0, 401);
    assert_eq!(send(&other, "GET /v1/events", &auth, "").0, 401);
    assert_eq!(send(&server, "GET /v1/events", "", "").0, 401);
    assert_eq!(send(&server, "GET /v1/space/list", &auth, "").0, 405);
    assert_eq!(send(&server, "POST /v2/space/list", &auth, "").0, 404);
    assert_eq!(send(&server, "POST /v1/space/list", &auth, "{}").0, 415);
    assert_eq!(
        send(&server, "POST /v1/space/list?token=x", &auth, "").0,
        400
    );
    let json_headers = format!("{auth}Content-Type: application/json\r\n");
    assert_eq!(
        send(
            &server,
            "POST /v1/space/list",
            &json_headers,
            &" ".repeat(MAX_REQUEST_BYTES + 1)
        )
        .0,
        413
    );
    let (status, error) = post(&server, SPACE_LIST, json!({"password":"do-not-echo"}));
    assert_eq!(status, 400);
    assert_eq!(error["code"], "INVALID_REQUEST");
    assert!(!error.to_string().contains("do-not-echo"));
    assert_eq!(
        post(&server, FILE_PREVIEW, json!({"name":"图片"})).1["code"],
        "INVALID_REQUEST"
    );
    assert_eq!(data(&server, TRANSFER_CANCEL, json!({})), false);

    // 创建容器并导入超过请求上限的非 UTF-8 文件。正文只传路径，不应出现文件字节。
    let spaces = data(&server, SPACE_LIST, json!({}));
    let space = spaces
        .as_array()
        .unwrap()
        .iter()
        .find(|space| space["isDefault"] == true)
        .unwrap();
    let issued = data(
        &server,
        SESSION_CREATE,
        json!({"space":space["id"],"name":"协议验收","password":"test-password"}),
    );
    assert_eq!(
        post(&other, CONTAINER_REFRESH, json!({})).1["code"],
        "NOT_OPEN"
    );
    server.session = Some(issued["token"].as_str().unwrap().into());
    // 与 HTTP 共用认证，订阅后即便尚未开始传输也应收到一条空闲快照。
    let mut socket = subscribe(&server, server.session.as_deref().unwrap());
    let event: Value = serde_json::from_str(socket.read().unwrap().to_text().unwrap()).unwrap();
    assert_eq!(event["event"], "progress");
    assert_eq!(event["data"]["operation"], "");

    let source = root.path().join("说明.jpg");
    let bytes = vec![0xff; MAX_REQUEST_BYTES + 100];
    std::fs::write(&source, &bytes).unwrap();
    let import = json!({"sources":[source],"directory":""});
    let view = data(&server, FILE_IMPORT_STREAM, import.clone());
    assert_eq!(view["files"][0]["size"], bytes.len());
    let destination = root.path().join("预览.bin");
    assert_eq!(
        data(
            &server,
            FILE_EXPORT,
            json!({"name":"说明.jpg","destination":destination})
        ),
        Value::Null
    );
    assert_eq!(std::fs::read(destination).unwrap(), bytes);

    // 两种路径预览都不能覆盖已有文件，响应也不能包含文件字节。
    let preview = root.path().join("限量预览.bin");
    let read = json!({"name":"说明.jpg","destination":preview});
    assert_eq!(data(&server, FILE_PREVIEW, read.clone()), Value::Null);
    assert_eq!(std::fs::read(&preview).unwrap(), bytes);
    std::fs::write(&preview, b"existing").unwrap();
    assert_ne!(post(&server, FILE_PREVIEW, read).0, 200);
    assert_eq!(std::fs::read(&preview).unwrap(), b"existing");

    // 同名再次导入，分别验证提交跳过和取消。两条控制请求都必须能越过在途主请求。
    for cancel in [false, true] {
        thread::scope(|scope| {
            let worker = scope.spawn(|| post(&server, FILE_IMPORT_STREAM, import.clone()));
            let batch = wait_conflict(&server);
            assert_eq!(
                post(&server, FILE_DELETE, json!({"name":"busy"})).1["code"],
                "BUSY"
            );
            assert_eq!(
                data(&server, CONTAINER_REFRESH, json!({}))["path"],
                view["path"]
            );
            let temporary = root.path().join(format!("并行预览-{cancel}.bin"));
            data(
                &server,
                FILE_PREVIEW_EXPORT,
                json!({"name":"说明.jpg","destination":temporary}),
            );
            assert_eq!(std::fs::read(temporary).unwrap(), bytes);
            let progress = data(&server, TRANSFER_PROGRESS, json!({}));
            assert_eq!(progress["operation"], "import");
            if cancel {
                assert_eq!(data(&server, TRANSFER_CANCEL, json!({})), true);
                assert_ne!(worker.join().unwrap().0, 200);
            } else {
                let mut saw_progress = false;
                for _ in 0..20 {
                    let event: Value =
                        serde_json::from_str(socket.read().unwrap().to_text().unwrap()).unwrap();
                    if event["data"]["operation"] == "import" && event["data"]["waiting_files"] == 1
                    {
                        saw_progress = true;
                        break;
                    }
                }
                assert!(saw_progress);
                data(
                    &server,
                    TRANSFER_RESOLVE_CONFLICTS,
                    json!({"direction":"import","id":batch["id"],"resolutions":[{"target":"说明.jpg","action":"skip"}]}),
                );
                assert_eq!(worker.join().unwrap().0, 200);
            }
        });
    }
    data(&server, CONTAINER_LOCK, json!({}));
    assert_eq!(
        post(&server, CONTAINER_REFRESH, json!({})).1["code"],
        "INVALID_SESSION"
    );
    server.session = None;
    // 命令定位结果仅本实例可用，元数据只允许返回展示字段，计划一次性提交。
    let handle = data(
        &server,
        CONTAINER_RESOLVE_PREPARE,
        json!({"selector":view["path"]}),
    );
    let metadata = json!({"id":handle["id"],"password":"test-password"});
    assert_ne!(post(&other, CONTAINER_METADATA, metadata.clone()).0, 200);
    let summary = data(&server, CONTAINER_METADATA, metadata.clone());
    assert_eq!(summary["files"][0]["original_name"], "说明.jpg");
    for field in ["data_keys", "nonce", "version_history", "test-password"] {
        assert!(!summary.to_string().contains(field));
    }
    let output = root.path().join("命令备份.veil");
    let plan = data(
        &server,
        PACKAGE_PACK_PREPARE,
        json!({"selector":view["path"],"output":output}),
    );
    assert_ne!(post(&server, CONTAINER_METADATA, metadata).0, 200);
    let commit = json!({"id":plan["id"],"password":"test-password"});
    assert_ne!(post(&other, PACKAGE_PACK_COMMIT, commit.clone()).0, 200);
    assert!(!output.exists());
    assert_eq!(
        data(&server, PACKAGE_PACK_COMMIT, commit.clone())["file_count"],
        1
    );
    assert_eq!(
        post(&server, PACKAGE_PACK_COMMIT, commit).1["code"],
        "INVALID_INPUT"
    );

    // 停服时仍有冲突等待确认，不应留下阻塞工作线程、监听端口或可用订阅。
    let opened = data(
        &server,
        SESSION_OPEN,
        json!({"path":view["path"],"password":"test-password"}),
    );
    assert_ne!(opened["token"], issued["token"]);
    server.session = Some(opened["token"].as_str().unwrap().into());
    let _pending = submit(
        &server,
        "POST /v1/file/import/stream",
        &headers(&server),
        &import.to_string(),
    );
    wait_conflict(&server);
    let address = server.address();
    drop(server);
    assert!(TcpStream::connect(address).is_err());
    // 关闭前可能还有已送入缓冲的进度帧，先消费它们再检查连接确实结束。
    loop {
        match socket.read() {
            Ok(_) => continue,
            Err(tungstenite::Error::Io(error))
                if matches!(
                    error.kind(),
                    std::io::ErrorKind::WouldBlock | std::io::ErrorKind::TimedOut
                ) =>
            {
                panic!("订阅未在停服后关闭")
            }
            Err(_) => break,
        }
    }
}
