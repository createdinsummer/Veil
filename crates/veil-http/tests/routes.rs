//! 在独立应用目录通过真实回环连接验证具名路由和会话隔离。
//! 同一个测试进程只配置一次应用库，写入和删除只指向临时夹具。
mod common;
use common::*;
use serde_json::{Value, json};
use std::{
    io::Write,
    path::Path,
    thread,
    time::{Duration, Instant},
};
use tungstenite::Message;
use veil_protocol::{MAX_REQUEST_BYTES, params::*};

/// 检查认证、对象形状及已移除的路由。
fn boundaries(server: &Client, other: &Client) {
    let auth = headers(server);
    assert_eq!(send(server, "POST /v1/space/list", "", "{}").0, 401);
    assert_eq!(send(other, "POST /v1/container/recent", &auth, "{}").0, 401);
    assert_eq!(send(server, "GET /v1/space/list", &auth, "").0, 405);
    assert_eq!(
        send(server, "POST /v1/space/list?bad=1", &auth, "{}").0,
        400
    );
    assert_eq!(
        send(
            server,
            "POST /v1/space/list",
            &auth,
            &" ".repeat(MAX_REQUEST_BYTES + 1)
        )
        .0,
        413
    );
    for path in [
        "/v1/container/copy",
        "/v1/file/compare",
        "/v1/file/preview_file",
        "/v1/call",
        "/v1/container/open",
        "/v1/container/create",
        "/v1/package/unpack",
        "/v1/command",
        "/v1/operate",
    ] {
        assert_eq!(post(server, path, json!({})).0, 404);
    }
    for (path, body) in [
        (SPACE_LIST, json!([])),
        (CONTAINER_RECENT, json!({"operation":"list_recents"})),
        (TRANSFER_CONFLICTS, json!({})),
        (TRANSFER_CONFLICTS, json!({"direction":"other"})),
        (
            FILE_DELETE,
            json!({"name":"file","path":"file","id":"id","password":"hidden"}),
        ),
        (FILE_DELETE, json!({"path":"file","id":"id"})),
        (FILE_DELETE, json!({"name":"file","password":null})),
        (
            FILE_IMPORT_MAPPED,
            json!({"id":"id","password":"hidden","source":"a","kind":"import"}),
        ),
        (LINK_CREATE_COMMIT, json!({"id":"id","password":"hidden"})),
    ] {
        let (status, response) = post(server, path, body);
        assert_eq!(status, 400, "{path}");
        assert_eq!(response["code"], "INVALID_REQUEST");
        assert!(!response.to_string().contains("hidden"));
    }
    for path in [CONTAINER_REFRESH, CONTAINER_POLL, CONTAINER_LOCK] {
        assert_eq!(post(server, path, json!({})).1["code"], "NOT_OPEN");
    }
}

/// 新计划替换旧定位，类型错用或跨实例失败不消耗原计划。真正进入提交后失败也不可重放。
fn plans(server: &Client, other: &Client, root: &Path, view: &Value) {
    let handle = data(
        server,
        CONTAINER_RESOLVE_PREPARE,
        json!({"selector":view["path"]}),
    );
    let credentials = json!({"id":handle["id"],"password":"secret"});
    let summary = data(server, CONTAINER_METADATA, credentials.clone());
    assert_eq!(summary["files"][0]["original_name"], "photo.jpg");
    for field in ["data_keys", "version_history", "secret", "nonce"] {
        assert!(!summary.to_string().contains(field));
    }
    assert_eq!(
        post(other, CONTAINER_METADATA, credentials.clone()).1["code"],
        "INVALID_INPUT"
    );
    let missing = root.join("missing");
    let failure = post(
        server,
        FILE_IMPORT_MAPPED,
        json!({"id":handle["id"],"password":"secret","source":missing}),
    )
    .1;
    assert_eq!(failure["code"], "SOURCE_NOT_FOUND");
    assert_eq!(failure["path"], json!(missing));
    let output = root.join("backup.veil");
    let prepare = json!({"selector":view["path"],"output":output});
    let first = data(server, PACKAGE_PACK_PREPARE, prepare.clone());
    assert_eq!(
        post(server, CONTAINER_METADATA, credentials).1["code"],
        "INVALID_INPUT"
    );
    let commit = json!({"id":first["id"],"password":"secret"});
    assert_eq!(
        post(other, PACKAGE_PACK_COMMIT, commit.clone()).1["code"],
        "INVALID_INPUT"
    );
    assert_eq!(
        post(server, CONTAINER_CREATE_COMMIT, commit.clone()).1["code"],
        "INVALID_INPUT"
    );
    assert!(!output.exists());
    assert_eq!(
        data(server, PACKAGE_PACK_COMMIT, commit.clone())["file_count"],
        1
    );
    assert_eq!(
        post(server, PACKAGE_PACK_COMMIT, commit).1["code"],
        "INVALID_INPUT"
    );
    let failure = post(server, PACKAGE_PACK_PREPARE, prepare).1;
    assert_eq!(failure["path"], json!(output));
    let bad = root.join("occupied.veil");
    let prepare = json!({"selector":view["path"],"output":bad});
    let old = data(server, PACKAGE_PACK_PREPARE, prepare.clone());
    let current = data(server, PACKAGE_PACK_PREPARE, prepare);
    assert_eq!(
        post(
            server,
            PACKAGE_PACK_COMMIT,
            json!({"id":old["id"],"password":"secret"})
        )
        .1["code"],
        "INVALID_INPUT"
    );
    std::fs::write(&bad, b"keep").unwrap();
    let args = json!({"id":current["id"],"password":"secret"});
    assert_eq!(
        post(server, PACKAGE_PACK_COMMIT, args.clone()).1["code"],
        "PACK_OUTPUT_EXISTS"
    );
    assert_eq!(
        post(server, PACKAGE_PACK_COMMIT, args).1["code"],
        "INVALID_INPUT"
    );
    assert_eq!(std::fs::read(bad).unwrap(), b"keep");
}

/// 长任务断开连接不撤销任务或提前让出许可。查询、预览、决议和锁定必须仍可进入。
fn pending(server: &Client, root: &Path, request: &Value) {
    let stream = submit(
        server,
        "POST /v1/file/import/stream",
        &headers(server),
        &request.to_string(),
    );
    let deadline = Instant::now() + Duration::from_secs(12);
    let batch = loop {
        let batch = data(server, TRANSFER_CONFLICTS, json!({"direction":"import"}));
        if !batch.is_null() {
            break batch;
        }
        assert!(Instant::now() < deadline);
        thread::sleep(Duration::from_millis(20));
    };
    drop(stream);
    assert_eq!(post(server, SPACE_LIST, json!({})).1["code"], "BUSY");
    assert_eq!(post(server, CONTAINER_RECENT, json!({})).1["code"], "BUSY");
    assert_eq!(
        data(server, TRANSFER_CONFLICTS, json!({"direction":"import"})),
        batch
    );
    assert!(data(server, TRANSFER_CONFLICTS, json!({"direction":"export"})).is_null());
    assert_ne!(
        post(
            server,
            TRANSFER_RESOLVE_CONFLICTS,
            json!({"direction":"import","id":batch["id"],"resolutions":[]})
        )
        .0,
        200
    );
    assert_eq!(
        data(server, TRANSFER_CONFLICTS, json!({"direction":"import"})),
        batch
    );
    let destination = root.join("preview");
    let preview = json!({"name":"photo.jpg","destination":destination});
    assert!(data(server, FILE_PREVIEW, preview.clone()).is_null());
    assert_ne!(post(server, FILE_PREVIEW_EXPORT, preview).0, 200);
    assert_eq!(
        data(server, TRANSFER_PROGRESS, json!({}))["operation"],
        "import"
    );
    assert!(data(server, CONTAINER_REFRESH, json!({}))["files"].is_array());
    data(
        server,
        TRANSFER_RESOLVE_CONFLICTS,
        json!({"direction":"import","id":batch["id"],"resolutions":[{"target":"photo.jpg","action":"skip"}]}),
    );
    while post(server, SPACE_LIST, json!({})).0 == 409 {
        assert!(Instant::now() < deadline);
        thread::sleep(Duration::from_millis(20));
    }
    assert_eq!(
        data(server, TRANSFER_PROGRESS, json!({}))["skipped_files"],
        1
    );
}

/// 让备份的读租约等待超过会话有效期，期间不发送任何请求。
fn backup_while_locked(server: &Client, view: &Value, destination: &Path) {
    use veil_service::storage::locks::{LockManager, LockMode};
    let guard = LockManager::new(view["path"].as_str().unwrap(), "secret")
        .acquire_container(LockMode::Write)
        .unwrap();
    let stream = submit(
        server,
        &format!("POST {PACKAGE_PACK}"),
        &headers(server),
        &json!({"destination":destination}).to_string(),
    );
    let limit = Instant::now() + Duration::from_secs(10);
    while data(server, TRANSFER_PROGRESS, json!({}))["operation"]
        != veil_core::protocol::Operation::ExportPackage.as_ref()
    {
        assert!(Instant::now() < limit);
        thread::sleep(Duration::from_millis(20));
    }
    thread::sleep(Duration::from_millis(1200));
    assert_eq!(post(server, TRANSFER_PROGRESS, json!({})).0, 200);
    assert!(!destination.exists());
    guard.release().unwrap();
    assert_eq!(receive(stream, PACKAGE_PACK).0, 200);
    assert!(destination.is_file());
}

/// 真实导入、导出和加密备份在等待期间仍属于传输。
fn long_transfers(server: &mut Client, view: &Value, request: &Value, source: &Path) {
    let previous = server.session.take();
    data(
        server,
        SETTINGS_SET,
        json!({"key":"unlock_cache_seconds","value":1}),
    );
    let short = data(
        server,
        SESSION_OPEN,
        json!({"path":view["path"],"password":"secret"}),
    );
    data(
        server,
        SETTINGS_SET,
        json!({"key":"unlock_cache_seconds","value":3600}),
    );
    server.session = Some(short["token"].as_str().unwrap().into());

    let export = json!({"names":["photo.jpg"],"destination":source});
    for (route, direction, body) in [
        (FILE_IMPORT_STREAM, "import", request),
        (FILE_EXPORT_STREAM, "export", &export),
    ] {
        let stream = submit(
            server,
            &format!("POST {route}"),
            &headers(server),
            &body.to_string(),
        );
        let limit = Instant::now() + Duration::from_secs(12);
        let batch = loop {
            let batch = data(server, TRANSFER_CONFLICTS, json!({"direction":direction}));
            if !batch.is_null() {
                break batch;
            }
            assert!(Instant::now() < limit, "{direction}");
            thread::sleep(Duration::from_millis(20));
        };
        thread::sleep(Duration::from_millis(2200));
        data(
            server,
            TRANSFER_RESOLVE_CONFLICTS,
            json!({
                "direction":direction, "id":batch["id"],
                "resolutions":[{"target":batch["conflicts"][0]["target"], "action":"skip"}]
            }),
        );
        assert_eq!(receive(stream, route).0, 200);
        assert_eq!(
            data(server, TRANSFER_PROGRESS, json!({}))["skipped_files"],
            1
        );
    }
    backup_while_locked(server, view, &source.with_extension("veil"));
    thread::sleep(Duration::from_millis(600));
    assert_eq!(post(server, TRANSFER_PROGRESS, json!({})).0, 200);
    thread::sleep(Duration::from_millis(550));
    assert_eq!(
        post(server, CONTAINER_REFRESH, json!({})).1["code"],
        "INVALID_SESSION"
    );
    server.session = previous;
}

#[test]
fn routed_workflow() {
    let root = tempfile::tempdir().unwrap();
    veil_service::storage::app::configure_app_data_dir(root.path().join("app")).unwrap();
    #[cfg(debug_assertions)]
    veil_core::kdf::enable_fast_test_kdf();
    let mut server = Client::start();
    let other = Client::start();
    boundaries(&server, &other);
    let spaces = data(
        &server,
        SPACE_CREATE,
        json!({"name":"new","path":root.path().join("new")}),
    );
    assert_eq!(spaces, data(&server, SPACE_LIST, json!({})));
    assert_ne!(post(&server, SPACE_CREATE, json!({"name":"new"})).0, 200);
    let id = &spaces
        .as_array()
        .unwrap()
        .iter()
        .find(|x| x["name"] == "new")
        .unwrap()["id"];
    let main = data(
        &server,
        SESSION_CREATE,
        json!({"space":id,"name":"route","password":"secret"}),
    );
    let one = data(
        &server,
        SESSION_CREATE,
        json!({"space":id,"name":"pooled","password":"secret"}),
    );
    let two = data(
        &server,
        SESSION_OPEN,
        json!({"path":one["container"]["path"],"password":"secret"}),
    );
    let independent = data(
        &server,
        SESSION_CREATE,
        json!({"space":id,"name":"independent","password":"secret"}),
    );
    let c = independent["token"].as_str().unwrap();
    let a = one["token"].as_str().unwrap();
    let b = two["token"].as_str().unwrap();
    assert!(a != b);
    assert_eq!(
        post(&server, CONTAINER_REFRESH, json!({})).1["code"],
        "NOT_OPEN"
    );
    assert_eq!(
        post(&server, FILE_DELETE, json!({"name":"x"})).1["code"],
        "NOT_OPEN"
    );
    assert_eq!(
        send(
            &other,
            "POST /v1/container/refresh",
            &format!("{}{SESSION_HEADER}: {a}\r\n", headers(&other)),
            "{}"
        )
        .0,
        401
    );
    assert_eq!(
        send(
            &server,
            "POST /v1/container/refresh",
            &format!(
                "{}{SESSION_HEADER}: {a}\r\n{SESSION_HEADER}: {b}\r\n",
                headers(&server)
            ),
            "{}"
        )
        .0,
        401
    );
    let scoped = |token: &str, path: &str| {
        send(
            &server,
            &format!("POST {path}"),
            &format!("{}{SESSION_HEADER}: {token}\r\n", headers(&server)),
            "{}",
        )
    };
    // 同一令牌主动刷新可跨过原截止时间，后台读取不能延长空闲窗口。
    data(
        &server,
        SETTINGS_SET,
        json!({"key":"unlock_cache_seconds","value":1}),
    );
    let short = data(
        &server,
        SESSION_OPEN,
        json!({"path":one["container"]["path"],"password":"secret"}),
    );
    let short = short["token"].as_str().unwrap();
    data(
        &server,
        SETTINGS_SET,
        json!({"key":"unlock_cache_seconds","value":3600}),
    );
    thread::sleep(Duration::from_millis(550));
    // 先发请求头，等原截止时间过去后再发正文，验证认证时已续期。
    let mut slow = connect(&server);
    write!(
        slow,
        "POST {CONTAINER_REFRESH} HTTP/1.1\r\nHost: {}\r\nConnection: close\r\n\
         {}{SESSION_HEADER}: {short}\r\nContent-Length: 2\r\n\r\n",
        server.address(),
        headers(&server)
    )
    .unwrap();
    thread::sleep(Duration::from_millis(550));
    slow.write_all(b"{}").unwrap();
    assert_eq!(receive(slow, CONTAINER_REFRESH).0, 200);
    let mut events = subscribe(&server, short);
    assert!(matches!(events.read().unwrap(), Message::Text(_)));
    events.send(Message::Ping(Vec::new().into())).unwrap();
    assert!(matches!(events.read().unwrap(), Message::Pong(_)));
    assert_eq!(scoped(short, TRANSFER_PROGRESS).0, 200);
    for (route, body) in [
        (CONTAINER_POLL, json!({})),
        (TRANSFER_CONFLICTS, json!({"direction":"import"})),
        (TRANSFER_CONFLICTS, json!({"direction":"export"})),
    ] {
        assert_eq!(
            send(
                &server,
                &format!("POST {route}"),
                &format!("{}{SESSION_HEADER}: {short}\r\n", headers(&server)),
                &body.to_string()
            )
            .0,
            200
        );
    }
    thread::sleep(Duration::from_millis(550));
    // 已经过了请求头到达后的一个窗口。正文解码、业务执行与返回均不能再续期。
    let (status, error) = scoped(short, CONTAINER_REFRESH);
    assert_eq!(status, 401);
    assert_eq!(error["code"], "INVALID_SESSION");
    assert_eq!(scoped(short, TRANSFER_PROGRESS).0, 401);
    assert!(matches!(events.read().unwrap(), Message::Close(_)));
    for route in [SESSION_OPEN, SESSION_CREATE, SESSION_UNPACK] {
        assert_eq!(scoped(a, route).0, 401);
    }
    assert_eq!(scoped(a, CONTAINER_REFRESH).1["data"], one["container"]);
    assert_eq!(scoped(a, CONTAINER_LOCK).0, 200);
    assert_eq!(scoped(a, CONTAINER_REFRESH).0, 401);
    assert_eq!(scoped(b, CONTAINER_REFRESH).1["data"], one["container"]);
    let prepared = data(
        &server,
        CONTAINER_RESOLVE_PREPARE,
        json!({"selector":one["container"]["path"]}),
    );
    data(
        &server,
        CONTAINER_CHANGE_PASSWORD,
        json!({"id":prepared["id"],"password":"secret","new":"new-password","full":false}),
    );
    assert_eq!(scoped(b, CONTAINER_REFRESH).0, 401);
    assert_eq!(
        scoped(c, CONTAINER_REFRESH).1["data"],
        independent["container"]
    );
    assert_eq!(scoped(c, CONTAINER_LOCK).0, 200);
    let (status, denied) = post(
        &server,
        SESSION_OPEN,
        json!({"path":one["container"]["path"],"password":"secret"}),
    );
    assert_ne!(status, 200);
    assert!(denied["data"]["token"].is_null());
    let reopened = data(
        &server,
        SESSION_OPEN,
        json!({"path":one["container"]["path"],"password":"new-password"}),
    );
    assert_eq!(
        scoped(reopened["token"].as_str().unwrap(), CONTAINER_LOCK).0,
        200
    );
    server.session = Some(main["token"].as_str().unwrap().into());
    let source = root.path().join("photo.jpg");
    std::fs::write(&source, vec![0xff; MAX_REQUEST_BYTES + 1]).unwrap();
    let request = json!({"sources":[source],"directory":""});
    let view = data(&server, FILE_IMPORT_STREAM, request.clone());
    assert_eq!(view["files"][0]["size"], MAX_REQUEST_BYTES + 1);
    assert_eq!(view, data(&server, CONTAINER_REFRESH, json!({})));
    long_transfers(&mut server, &view, &request, &source);
    pending(&server, root.path(), &request);
    plans(&server, &other, root.path(), &view);
    let handle = data(
        &server,
        CONTAINER_RESOLVE_PREPARE,
        json!({"selector":view["path"]}),
    );
    assert_eq!(
        data(
            &server,
            FILE_DELETE,
            json!({"id":handle["id"],"password":"secret","path":"photo.jpg"})
        ),
        "file"
    );
    data(
        &server,
        FILE_CREATE_DIRECTORY,
        json!({"directory":"","name":"folder"}),
    );
    assert!(
        data(&server, FILE_DELETE, json!({"name":"folder"}))["directories"]
            .as_array()
            .unwrap()
            .is_empty()
    );
    // 锁定会话应唤醒等待冲突的任务，已关闭的令牌不能再用于取消。
    data(&server, FILE_IMPORT_STREAM, request.clone());
    let inflight = submit(
        &server,
        "POST /v1/file/import/stream",
        &headers(&server),
        &request.to_string(),
    );
    let deadline = Instant::now() + Duration::from_secs(12);
    while data(&server, TRANSFER_CONFLICTS, json!({"direction":"import"})).is_null() {
        assert!(Instant::now() < deadline);
        thread::sleep(Duration::from_millis(20));
    }
    // 仅持有端点凭证时，看不到会话的冲突，也无法代替该会话取消传输。
    let selected = server.session.take();
    assert!(data(&server, TRANSFER_CONFLICTS, json!({"direction":"import"})).is_null());
    assert_eq!(data(&server, TRANSFER_CANCEL, json!({})), false);
    assert_eq!(data(&server, TRANSFER_PROGRESS, json!({}))["operation"], "");
    server.session = selected;
    data(&server, CONTAINER_LOCK, json!({}));
    let (_, reply) = receive(inflight, FILE_IMPORT_STREAM);
    assert_eq!(reply["code"], "IMPORT_CANCELLED");
    assert_eq!(
        post(&server, TRANSFER_CANCEL, json!({})).1["code"],
        "INVALID_SESSION"
    );
    drop(server);
}
