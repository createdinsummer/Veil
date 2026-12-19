use serde_json::{Value, json};
use std::{
    io::{Read, Write},
    net::TcpStream,
    path::Path,
    ptr, slice,
    time::{Duration, Instant},
};
use veil_macos_bridge::*;
use veil_protocol::params::*;

#[derive(serde::Deserialize)]
struct Endpoint {
    address: std::net::SocketAddr,
    token: String,
}

impl Endpoint {
    fn post(&self, session: Option<&str>, path: &str, body: Value) -> Value {
        let mut stream = TcpStream::connect(self.address).unwrap();
        stream
            .set_read_timeout(Some(Duration::from_secs(30)))
            .unwrap();
        let body = body.to_string();
        let header = session
            .map(|t| format!("{SESSION_HEADER}: {t}\r\n"))
            .unwrap_or_default();
        write!(stream, "POST {path} HTTP/1.1\r\nHost: {}\r\nAuthorization: Bearer {}\r\n{header}Content-Type: application/json\r\nConnection: close\r\nContent-Length: {}\r\n\r\n{body}", self.address, self.token, body.len()).unwrap();
        let mut response = String::new();
        stream.read_to_string(&mut response).unwrap();
        serde_json::from_str(response.split_once("\r\n\r\n").unwrap().1).unwrap()
    }

    fn data(&self, session: Option<&str>, path: &str, body: Value) -> Value {
        let mut reply = self.post(session, path, body);
        assert_eq!(reply["status"], "ok", "{path} {}", reply["code"]);
        reply["data"].take()
    }
}

#[test]
fn rejects_missing_server_handle() {
    let buffer = unsafe { veil_http_endpoint(ptr::null()) };
    assert_eq!(buffer.kind, 1);
    unsafe {
        veil_buffer_free(buffer);
    }
}

#[test]
fn native_workflow() {
    let root = tempfile::TempDir::new().unwrap();
    let output = std::process::Command::new(std::env::current_exe().unwrap())
        .args(["--exact", "native_worker", "--nocapture"])
        .env("VEIL_APP_DATA_DIR", root.path().join("app"))
        .env("VEIL_NATIVE_TEST_ROOT", root.path())
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "{}\n{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
    // --exact 没有匹配到用例时也会返回成功，核对工作进程实际生成的备份。
    assert!(root.path().join("备份.veil").is_file());
}

/// 原生链路端到端测试（子进程运行）：覆盖 建空间→建容器→导入冲突→
/// 预览→导出→锁定→解锁→删容器 的完整业务流，并抽查日志脱敏。
#[test]
/// 入参：无；由 Rust 测试运行器调用，场景数据在测试体内准备。
/// 返回值：无；正常执行至末尾表示本场景通过。
/// 异常：测试准备、业务调用或断言中的 panic 会使测试失败，不作为生产错误返回。
/// 注意事项：本方法仅验证注释所述场景；涉及的环境和资源按测试体中的方式初始化与清理。
fn native_worker() {
    let Some(root) = std::env::var_os("VEIL_NATIVE_TEST_ROOT") else {
        return;
    };
    #[cfg(debug_assertions)]
    veil_core::kdf::enable_fast_test_kdf();
    let server = veil_http_start();
    assert!(!server.is_null());
    let buffer = unsafe { veil_http_endpoint(server) };
    assert_eq!(buffer.kind, 0);
    let endpoint: Endpoint =
        serde_json::from_slice(unsafe { slice::from_raw_parts(buffer.data, buffer.length) })
            .unwrap();
    unsafe {
        veil_buffer_free(buffer);
    }
    assert!(endpoint.address.ip().is_loopback());
    assert_eq!(endpoint.token.len(), 64);
    let root = Path::new(&root);
    let malformed = endpoint.post(None, SPACE_LIST, json!({"password":"secret-do-not-log"}));
    assert_eq!(malformed["code"], "INVALID_REQUEST");
    assert!(!malformed.to_string().contains("secret-do-not-log"));
    let spaces = endpoint.data(None, SPACE_LIST, json!({}));
    let space = &spaces
        .as_array()
        .unwrap()
        .iter()
        .find(|s| s["isDefault"] == true)
        .unwrap()["id"];
    let device = endpoint.data(None, SETTINGS_SYSTEM, json!({"key":"device_id"}));
    assert!(veil_core::metadata::is_uuid_v4(device.as_str().unwrap()));
    assert_eq!(
        endpoint.post(None, SETTINGS_SYSTEM, json!({"key":"unknown_key"}))["status"],
        "error"
    );
    endpoint.data(None, SPACE_SET_DEFAULT, json!({"id":space}));

    let issued = endpoint.data(
        None,
        SESSION_CREATE,
        json!({"space":space,"name":"原生客户端测试","password":"test-password"}),
    );
    let session = Some(issued["token"].as_str().unwrap());
    let container = &issued["container"];
    let path = Path::new(container["path"].as_str().unwrap());
    assert!(path.join("veil.db").is_file());
    let source = root.join("说明.txt");
    std::fs::write(&source, "SwiftUI 与 Rust 共用真实服务。\n").unwrap();
    let import = json!({"sources":[source],"directory":""});
    endpoint.data(session, FILE_IMPORT, import.clone());
    std::thread::scope(|scope| {
        let importing = scope.spawn(|| endpoint.data(session, FILE_IMPORT_STREAM, import));
        let deadline = Instant::now() + Duration::from_secs(20);
        let batch = loop {
            let batch = endpoint.data(session, TRANSFER_CONFLICTS, json!({"direction":"import"}));
            if !batch.is_null() {
                break batch;
            }
            if Instant::now() > deadline {
                endpoint.post(session, TRANSFER_CANCEL, json!({}));
                panic!("未收到冲突批次");
            }
            std::thread::sleep(Duration::from_millis(10));
        };
        assert_eq!(batch["conflicts"][0]["sameContent"], true);
        endpoint.data(session,TRANSFER_RESOLVE_CONFLICTS,json!({"direction":"import","id":batch["id"],"resolutions":[{"target":"说明.txt","action":"skip"}]}));
        importing.join().unwrap();
    });
    let preview = root.join("预览.txt");
    endpoint.data(
        session,
        FILE_PREVIEW,
        json!({"name":"说明.txt","destination":preview}),
    );
    let bytes = std::fs::read(&source).unwrap();
    assert_eq!(std::fs::read(&preview).unwrap(), bytes);
    let exported = root.join("导出.txt");
    let export = json!({"name":"说明.txt","destination":exported});
    endpoint.data(session, FILE_EXPORT, export.clone());
    assert_eq!(std::fs::read(&exported).unwrap(), bytes);
    assert_eq!(
        endpoint.post(session, FILE_EXPORT, export)["status"],
        "error"
    );
    endpoint.data(session, CONTAINER_LOCK, json!({}));
    assert_eq!(
        endpoint.post(
            session,
            FILE_PREVIEW,
            json!({"name":"说明.txt","destination":preview})
        )["code"],
        "INVALID_SESSION"
    );
    assert_eq!(
        endpoint.post(None, SESSION_OPEN, json!({"path":path,"password":"wrong"}))["status"],
        "error"
    );
    let reopened = endpoint.data(
        None,
        SESSION_OPEN,
        json!({"path":path,"password":"test-password"}),
    );
    let token = reopened["token"].as_str().unwrap();
    let session = Some(token);
    let logs = root.join("logs.json");
    endpoint.data(None, DIAGNOSTICS_EXPORT_LOGS, json!({"destination":logs}));
    let text = std::fs::read_to_string(logs).unwrap();
    let records: Vec<Value> = serde_json::from_str(&text).unwrap();
    for sensitive in [
        "test-password",
        "secret-do-not-log",
        "说明.txt",
        root.to_str().unwrap(),
        endpoint.token.as_str(),
        token,
    ] {
        assert!(!text.contains(sensitive));
    }
    assert!(records.iter().any(|r| {
        r["operation"] == "ExportSessionFile"
            && r["code"] == "IO_ALREADY_EXISTS"
            && r["context"]["phase"].is_string()
    }));
    assert!(!records.iter().any(|r| r["code"] == "NOT_OPEN"));
    assert!(records.iter().any(|r| r["operation"] == "OpenContainer"));

    let package = root.join("备份.veil");
    endpoint.data(session, PACKAGE_PACK, json!({"destination":package}));
    endpoint.data(session, FILE_DELETE, json!({"name":"说明.txt"}));
    let spaces = endpoint.data(session, CONTAINER_DELETE, json!({"id":container["id"]}));
    assert!(spaces.as_array().unwrap().iter().all(|space| {
        space["containers"]
            .as_array()
            .unwrap()
            .iter()
            .all(|item| item["id"] != container["id"])
    }));
    assert!(!path.exists());
    assert_eq!(
        endpoint.post(session, CONTAINER_REFRESH, json!({}))["code"],
        "INVALID_SESSION"
    );
    let recents = endpoint.data(None, CONTAINER_RECENT, json!({}));
    assert!(
        recents
            .as_array()
            .unwrap()
            .iter()
            .all(|item| item["id"] != container["id"])
    );

    // 备份恢复后必须用新令牌读取，旧令牌和未绑定的端点均不能访问。
    let restored = endpoint.data(
        None,
        SESSION_UNPACK,
        json!({"space":space,"path":package,"password":"test-password"}),
    );
    let restored_token = Some(restored["token"].as_str().unwrap());
    assert!(restored_token != session);
    assert_eq!(
        endpoint.post(None, CONTAINER_REFRESH, json!({}))["code"],
        "NOT_OPEN"
    );
    assert_eq!(
        endpoint.post(session, CONTAINER_REFRESH, json!({}))["code"],
        "INVALID_SESSION"
    );
    let view = endpoint.data(restored_token, CONTAINER_REFRESH, json!({}));
    assert_eq!(view["id"], container["id"]);
    assert_eq!(view["files"][0]["name"], "说明.txt");
    endpoint.data(restored_token, CONTAINER_LOCK, json!({}));
    unsafe {
        veil_http_stop(server);
    }
    assert!(TcpStream::connect(endpoint.address).is_err());
}
