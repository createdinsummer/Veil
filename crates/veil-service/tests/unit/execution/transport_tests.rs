use crate::ExecutionService;
use crate::execution::transport::*;
use crate::execution::{ExecutionOwner, Liveness};
use std::io::Write;
use std::net::{Ipv4Addr, TcpListener, TcpStream};
use std::time::{Duration, Instant};

#[test]
/// 验证无效认证或畸形请求不会被当成执行身份死亡的证据。
/// 入参：无；由 Rust 测试运行器调用，场景数据在测试体内准备。
/// 返回值：无；正常执行至末尾表示本场景通过。
/// 异常：测试准备、业务调用或断言中的 panic 会使测试失败，不作为生产错误返回。
/// 注意事项：本方法仅验证注释所述场景；涉及的环境和资源按测试体中的方式初始化与清理。
fn endpoint_authentication_and_invalid_requests_never_report_dead() {
    let service = ExecutionService::global().unwrap();
    let server = service.listen().unwrap();
    let task = service.enter_task("查询测试任务");
    let owner = task.owner().clone();
    // 凭证正确、身份在册：应回答 Alive。
    assert_eq!(
        query(server.endpoint(), &owner, Duration::from_secs(1)).unwrap(),
        Liveness::Alive
    );
    // 凭证错误：请求被拒绝。
    let mut endpoint = serde_json::to_value(server.endpoint()).unwrap();
    let capability = endpoint["capability"].as_str().unwrap();
    assert!(!format!("{:?}", server.endpoint()).contains(capability));
    endpoint["capability"] = "not-the-capability".into();
    let wrong_key = serde_json::from_value(endpoint).unwrap();
    assert!(query(&wrong_key, &owner, Duration::from_secs(1)).is_err());
    // 端点地址被改成外部地址：本地校验拒绝。
    let mut external = server.endpoint().clone();
    external.address = "192.0.2.1:12345".parse().unwrap();
    assert!(query(&external, &owner, Duration::from_secs(1)).is_err());
    // 任务作用域结束＝任务身份注销：应回答 Dead。
    drop(task);
    assert_eq!(
        query(server.endpoint(), &owner, Duration::from_secs(1)).unwrap(),
        Liveness::Dead
    );
    // 未登记的任务：回答 Unknown。
    let unknown = ExecutionOwner::Task {
        process: service.runtime().process().clone(),
        task_id: "not-registered".into(),
    };
    assert_eq!(
        query(server.endpoint(), &unknown, Duration::from_secs(1)).unwrap(),
        Liveness::Unknown
    );
}

#[test]
/// 验证请求不完整或超长时只拒绝当前消息，不会停止控制端服务。
/// 入参：无；由 Rust 测试运行器调用，场景数据在测试体内准备。
/// 返回值：无；正常执行至末尾表示本场景通过。
/// 异常：测试准备、业务调用或断言中的 panic 会使测试失败，不作为生产错误返回。
/// 注意事项：本方法仅验证注释所述场景；涉及的环境和资源按测试体中的方式初始化与清理。
fn partial_or_oversized_requests_do_not_stop_control_service() {
    let service = ExecutionService::global().unwrap();
    let server = service.listen().unwrap();
    // 声明超长但未发完就断开：服务端应存活。
    let mut oversized = TcpStream::connect(server.endpoint().address).unwrap();
    oversized
        .write_all(&((MAX_MESSAGE + 1) as u32).to_be_bytes())
        .unwrap();
    drop(oversized);
    // 只发 1 字节的残缺前缀：服务端应存活。
    let mut partial = TcpStream::connect(server.endpoint().address).unwrap();
    partial.write_all(&[0]).unwrap();
    drop(partial);
    // 经历上述恶意输入后，正常查询仍能工作。
    assert_eq!(
        query(
            server.endpoint(),
            &service.runtime().process_owner(),
            Duration::from_secs(2)
        )
        .unwrap(),
        Liveness::Alive
    );
}

#[test]
/// 验证探测超时只表示本次无法确认，不会错误回收仍存活的执行者。
/// 入参：无；由 Rust 测试运行器调用，场景数据在测试体内准备。
/// 返回值：无；正常执行至末尾表示本场景通过。
/// 注意事项：本方法仅验证注释所述场景；涉及的环境和资源按测试体中的方式初始化与清理。
/// 异常：测试准备或断言失败会 panic；场景中预期的错误由测试体捕获或核对，不作为生产错误返回。
fn timeout_is_an_error_not_evidence_of_death() {
    // 造一个没人应答的端点（监听但从不 accept）。
    let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
    let server = ExecutionService::global().unwrap().listen().unwrap();
    let mut endpoint = server.endpoint().clone();
    endpoint.address = listener.local_addr().unwrap();
    let owner = ExecutionOwner::Process {
        process: endpoint.process.clone(),
    };
    // 超时必须快速返回错误，绝不能当「已死亡」结论。
    let started = Instant::now();
    assert!(query(&endpoint, &owner, Duration::from_millis(30)).is_err());
    assert!(started.elapsed() < Duration::from_secs(2));
    assert!(query(&endpoint, &owner, Duration::ZERO).is_err());
}

#[test]
/// 验证跨多个数据片段到达的合法请求能在期限内完成解析。
/// 入参：无；由 Rust 测试运行器调用，场景数据在测试体内准备。
/// 返回值：无；正常执行至末尾表示本场景通过。
/// 异常：测试准备、业务调用或断言中的 panic 会使测试失败，不作为生产错误返回。
/// 注意事项：本方法仅验证注释所述场景；涉及的环境和资源按测试体中的方式初始化与清理。
fn fragmented_request_is_accepted_before_deadline() {
    let service = ExecutionService::global().unwrap();
    let server = service.listen().unwrap();
    let endpoint = server.endpoint();
    let wire = serde_json::to_value(endpoint).unwrap();
    let request = serde_json::json!({
        "version": PROTOCOL_VERSION,
        "process": endpoint.process,
        "capability": wire["capability"],
        "owner": service.runtime().process_owner(),
    });
    // 手工构造一帧报文，故意拆成两段发送。
    let body = serde_json::to_vec(&request).unwrap();
    let mut frame = (body.len() as u32).to_be_bytes().to_vec();
    frame.extend(body);
    let mut stream = TcpStream::connect(endpoint.address).unwrap();
    // 先发 1 字节，停顿后发剩余部分：分片应在截止时间前被完整接受。
    stream.write_all(&frame[..1]).unwrap();
    std::thread::sleep(Duration::from_millis(20));
    stream.write_all(&frame[1..]).unwrap();
    let reply: serde_json::Value =
        receive(&mut stream, Instant::now() + Duration::from_secs(1)).unwrap();
    assert_eq!(reply["liveness"], serde_json::json!(Liveness::Alive));
}
