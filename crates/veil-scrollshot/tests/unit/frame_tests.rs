use crate::frame::*;
use std::io::Cursor;

/// 验证 PPM 解析不会把像素区的空白字节（\n、\r、空格）误当成分隔符，
/// 且同一管道可以连续解析多帧。
#[test]
/// 入参：无；由 Rust 测试运行器调用，场景数据在测试体内准备。
/// 返回值：无；正常执行至末尾表示本场景通过。
/// 异常：测试准备、业务调用或断言中的 panic 会使测试失败，不作为生产错误返回。
/// 注意事项：本方法仅验证注释所述场景；涉及的环境和资源按测试体中的方式初始化与清理。
fn ppm_stream_preserves_binary_whitespace_and_multiple_frames() {
    let bytes = b"P6\n# comment\n1 1\n255\n\n\r P6\n1 1\n255\n\x00\xff\x23";
    let mut reader = Cursor::new(bytes);
    assert_eq!(read_ppm(&mut reader).unwrap().unwrap().pixels(), b"\n\r ");
    assert_eq!(
        read_ppm(&mut reader).unwrap().unwrap().pixels(),
        &[0, 255, 35]
    );
    assert!(read_ppm(&mut reader).unwrap().is_none());
}

/// 验证截断的像素区与超大帧头都会触发错误而不是静默产生坏帧。
#[test]
/// 入参：无；由 Rust 测试运行器调用，场景数据在测试体内准备。
/// 返回值：无；正常执行至末尾表示本场景通过。
/// 注意事项：本方法仅验证注释所述场景；涉及的环境和资源按测试体中的方式初始化与清理。
/// 异常：测试准备或断言失败会 panic；场景中预期的错误由测试体捕获或核对，不作为生产错误返回。
fn truncated_frame_and_oversized_header_fail() {
    assert!(read_ppm(&mut Cursor::new(b"P6\n1 1\n255\n\x00")).is_err());
    assert!(read_ppm(&mut Cursor::new(b"P6\n4294967295 4294967295\n255\n")).is_err());
}
