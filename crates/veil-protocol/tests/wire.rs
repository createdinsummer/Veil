//! 文件作用：锁定原生客户端与 HTTP 共用的 JSON 字段、命名及空载荷含义。
//! 所属模块：独立协议兼容性测试；不需要监听端口、应用数据库或系统权限。

use serde_json::{Value, json};
use veil_protocol::{Event, Request, Response};

/// 验证典型操作及整批决议可由 Rust 客户端按约定编码并读回。
/// 入参：无；返回值：无；异常：值类型或字段名变化导致断言失败。
/// 注意事项：只比较 JSON 语义，不要求对象字段顺序一致。
#[test]
fn commands_round_trip() {
    for value in [
        json!({"operation":"list_spaces"}),
        json!({"operation":"stream_import_files","sources":["/tmp/照片.jpg"],"directory":""}),
        json!({"operation":"resolve_export_conflicts","id":"batch","resolutions":[{"target":"a","action":"overwrite"}]}),
        json!({"operation":"set_preference","key":"test","value":false}),
        json!({"operation":"transfer_progress"}),
        json!({"operation":"cancel_transfer"}),
    ] {
        let request: Request = serde_json::from_value(value.clone()).unwrap();
        assert_eq!(serde_json::to_value(request).unwrap(), value);
    }
}

/// 拒绝未知操作、参数缺失、无参操作附加字段、嵌套决议多余字段与重复判别标签。
/// 入参：无；返回值：无；异常：任意无效请求解码成功即失败。
/// 注意事项：重复键直接用文本测试，避免中间 JSON 对象消除重复项。
#[test]
fn invalid_commands_are_rejected() {
    for input in [
        r#"{"operation":"unknown"}"#,
        r#"{"operation":"export_file","name":"a"}"#,
        r#"{"operation":"lock","extra":1}"#,
        r#"{"operation":"resolve_import_conflicts","id":"b","resolutions":[{"target":"a","action":"skip","extra":1}]}"#,
        r#"{"operation":"lock","operation":"refresh"}"#,
    ] {
        assert!(serde_json::from_str::<Request>(input).is_err());
    }
}

/// 验证空成功、错误和进度事件的外层结构可无歧义解码。
/// 入参：无；返回值：无；异常：状态、稳定性标记或事件名称不兼容即失败。
/// 注意事项：不稳定导出的 null 仍表示成功，进度事件独立于最终 HTTP 结果。
#[test]
fn responses_and_events_have_distinct_tags() {
    let ok = json!({"status":"ok","data":null,"unstable":true});
    assert!(matches!(
        serde_json::from_value::<Response<()>>(ok).unwrap(),
        Response::Ok {
            data: (),
            unstable: true
        }
    ));
    let error = json!({"status":"error","code":"NOT_OPEN","message":"请先打开容器"});
    assert!(
        matches!(serde_json::from_value::<Response<Value>>(error).unwrap(), Response::Error {code, ..} if code == "NOT_OPEN")
    );
    let event = Event::Progress(json!({"operation":"import","phase":"processing"}));
    assert_eq!(
        serde_json::to_value(event).unwrap(),
        json!({"event":"progress","data":{"operation":"import","phase":"processing"}})
    );
}
