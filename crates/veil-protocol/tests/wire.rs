//! 文件作用：锁定原生客户端与 HTTP 共用的 JSON 字段、命名及空载荷含义。
//! 所属模块：独立路由的请求与响应测试；不需要监听端口、应用数据库或系统权限。

use serde_json::{Value, json};
use veil_protocol::{Event, Response, params::*};

fn round_trip<T: serde::de::DeserializeOwned + serde::Serialize>(value: Value) {
    let request: T = serde_json::from_value(value.clone()).unwrap();
    assert_eq!(serde_json::to_value(request).unwrap(), value);
}

#[test]
fn route_parameters_round_trip() {
    round_trip::<Empty>(json!({}));
    round_trip::<OpenContainer>(json!({"path":"/tmp/c","password":"test"}));
    round_trip::<CreateContainer>(json!({"space":"s","name":"c","password":"test"}));
    round_trip::<Unpack>(json!({"path":"/tmp/x.veil","space":"s","password":"test"}));
    round_trip::<ImportFiles>(json!({"sources":["/tmp/照片.jpg"],"directory":""}));
    round_trip::<ResolveConflicts>(
        json!({"direction":"export","id":"batch","resolutions":[{"target":"a","action":"overwrite"}]}),
    );
    round_trip::<SetPreference>(json!({"key":"test","value":false}));
}

#[test]
fn invalid_parameters_are_rejected() {
    assert!(serde_json::from_str::<Empty>(r#"{"operation":"lock"}"#).is_err());
    assert!(serde_json::from_str::<Empty>(r#"{"extra":1}"#).is_err());
    assert!(serde_json::from_str::<ExportFile>(r#"{"name":"a"}"#).is_err());
    assert!(
        serde_json::from_str::<OpenContainer>(r#"{"path":"x","password":"a","password":"b"}"#)
            .is_err()
    );
    assert!(
        serde_json::from_str::<OpenContainer>(r#"{"path":"x","password":"a","token":"b"}"#)
            .is_err()
    );
    assert!(serde_json::from_str::<ResolveConflicts>(r#"{"direction":"import","id":"b","resolutions":[{"target":"a","action":"skip","extra":1}]}"#).is_err());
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
