//! 在独立应用目录通过真实回环连接交叉调用具名路由和兼容入口。
//! 同一个测试进程只配置一次应用库，写入和删除只指向临时夹具。
mod common;
use common::*;
use serde_json::{Value, json};
use std::{
    path::Path,
    thread,
    time::{Duration, Instant},
};
use veil_http::Server;
use veil_protocol::{MAX_REQUEST_BYTES, params::*};

fn headers(server: &Server) -> String {
    format!(
        "Authorization: Bearer {}\r\nContent-Type: application/json\r\n",
        server.token()
    )
}
fn post(server: &Server, path: &str, body: Value) -> (u16, Value) {
    send(
        server,
        &format!("POST {path}"),
        &headers(server),
        &body.to_string(),
    )
}
fn data(server: &Server, path: &str, body: Value) -> Value {
    let (status, response) = post(server, path, body);
    assert_eq!(status, 200, "{path} {response}");
    assert_eq!(response["status"], "ok");
    assert!(response["unstable"].is_boolean());
    response.get("data").unwrap().clone()
}

/// 验证认证、对象形状与兼容入口一致。内部能力不能随模块迁移自动变成公开接口。
fn boundaries(server: &Server, other: &Server) {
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
    assert_eq!(
        post(server, CONTAINER_REFRESH, json!({})),
        call(server, json!({"operation":"refresh"}))
    );
    assert_eq!(
        post(server, CONTAINER_RECENT, json!({})),
        call(server, json!({"operation":"list_recents"}))
    );
    assert_eq!(
        post(server, SPACE_LIST, json!({})),
        call(server, json!({"operation":"list_spaces"}))
    );
}

/// 新计划替换旧定位，类型错用或跨实例失败不消耗原计划。真正进入提交后失败也不可重放。
fn plans(server: &Server, other: &Server, root: &Path, view: &Value) {
    let handle = data(
        server,
        CONTAINER_RESOLVE_PREPARE,
        json!({"selector":view["path"]}),
    );
    let credentials = json!({"id":handle["id"],"password":"secret"});
    let summary = data(server, CONTAINER_METADATA, credentials.clone());
    assert_eq!(summary["files"][0]["original_name"], "photo.jpg");
    assert_eq!(
        summary,
        ok(
            server,
            json!({"operation":"command","command":{"action":"operate","task":{"kind":"metadata"},"id":handle["id"],"password":"secret"}})
        )
    );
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
fn pending(server: &Server, root: &Path, request: &Value) {
    let stream = submit(
        server,
        "POST /v1/file/import/stream",
        &headers(server),
        &request.to_string(),
    );
    let deadline = Instant::now() + Duration::from_secs(12);
    let batch = loop {
        let batch = ok(server, json!({"operation":"poll_import_conflicts"}));
        if !batch.is_null() {
            break batch;
        }
        assert!(Instant::now() < deadline);
        thread::sleep(Duration::from_millis(20));
    };
    drop(stream);
    assert_eq!(
        call(server, json!({"operation":"list_spaces"})).1["code"],
        "BUSY"
    );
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

#[test]
fn routed_workflow() {
    let root = tempfile::tempdir().unwrap();
    veil_service::storage::app::configure_app_data_dir(root.path().join("app")).unwrap();
    #[cfg(debug_assertions)]
    veil_core::kdf::enable_fast_test_kdf();
    let server = Server::start().unwrap();
    let other = Server::start().unwrap();
    boundaries(&server, &other);
    let spaces = data(
        &server,
        SPACE_CREATE,
        json!({"name":"new","path":root.path().join("new")}),
    );
    assert_eq!(spaces, ok(&server, json!({"operation":"list_spaces"})));
    let old = ok(
        &server,
        json!({"operation":"create_space","name":"legacy","path":root.path().join("legacy")}),
    );
    assert_eq!(old, data(&server, SPACE_LIST, json!({})));
    assert_eq!(
        post(&server, SPACE_CREATE, json!({"name":"new"})),
        call(&server, json!({"operation":"create_space","name":"legacy"}))
    );
    let id = &spaces
        .as_array()
        .unwrap()
        .iter()
        .find(|x| x["name"] == "new")
        .unwrap()["id"];
    data(
        &server,
        CONTAINER_CREATE,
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
    let scoped = |token: &str, path: &str| {
        send(
            &server,
            &format!("POST {path}"),
            &format!("{}{SESSION_HEADER}: {token}\r\n", headers(&server)),
            "{}",
        )
    };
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
    let source = root.path().join("photo.jpg");
    std::fs::write(&source, vec![0xff; MAX_REQUEST_BYTES + 1]).unwrap();
    let request = json!({"sources":[source],"directory":""});
    let view = data(&server, FILE_IMPORT_STREAM, request.clone());
    assert_eq!(view["files"][0]["size"], MAX_REQUEST_BYTES + 1);
    assert_eq!(view, ok(&server, json!({"operation":"refresh"})));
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
    // 再次导入并等待重名，锁定和取消均通过新接口完成，停服等待在途请求退出。
    data(&server, FILE_IMPORT_STREAM, request.clone());
    let _inflight = submit(
        &server,
        "POST /v1/call",
        &headers(&server),
        &json!({"operation":"stream_import_files","sources":[source],"directory":""}).to_string(),
    );
    let deadline = Instant::now() + Duration::from_secs(12);
    while data(&server, TRANSFER_CONFLICTS, json!({"direction":"import"})).is_null() {
        assert!(Instant::now() < deadline);
        thread::sleep(Duration::from_millis(20));
    }
    data(&server, CONTAINER_LOCK, json!({}));
    assert_eq!(data(&server, TRANSFER_CANCEL, json!({})), true);
    drop(server);
}
