//! MIME 扩展名映射的单元测试。

use crate::mime::*;

/// 验证常见扩展名的大小写和多级路径处理。
#[test]
/// 入参：无；由 Rust 测试运行器调用，场景数据在测试体内准备。
/// 返回值：无；正常执行至末尾表示本场景通过。
/// 异常：测试准备、业务调用或断言中的 panic 会使测试失败，不作为生产错误返回。
/// 注意事项：本方法仅验证注释所述场景；涉及的环境和资源按测试体中的方式初始化与清理。
fn guesses_common_types() {
    // 大小写不敏感、能从多级路径取扩展名
    assert_eq!(guess_mime("a.JPG").as_deref(), Some("image/jpeg"));
    assert_eq!(
        guess_mime("photos/2024/clip.mp4").as_deref(),
        Some("video/mp4")
    );
    assert_eq!(guess_mime("song.flac").as_deref(), Some("audio/flac"));
    // 无扩展名 / 未知扩展名 → None
    assert_eq!(guess_mime("README"), None);
    assert_eq!(guess_mime("weird.xyz"), None);
}
