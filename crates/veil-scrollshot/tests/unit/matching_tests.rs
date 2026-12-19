use crate::RgbFrame;
use crate::matching::*;

/// 构造 16 帧人造画面：顶部 60 行、底部 60 行固定，中部纹理随帧号滚动；
/// 底部固定栏中 350~364 行带轻微动画（模拟压缩噪声），不应被当成正文。
#[test]
/// 入参：无；由 Rust 测试运行器调用，场景数据在测试体内准备。
/// 返回值：无；正常执行至末尾表示本场景通过。
/// 异常：测试准备、业务调用或断言中的 panic 会使测试失败，不作为生产错误返回。
/// 注意事项：本方法仅验证注释所述场景；涉及的环境和资源按测试体中的方式初始化与清理。
fn animated_footer_is_excluded_from_scroll_region() {
    let frames: Vec<_> = (0..16_usize)
        .map(|i| {
            let mut pixels = Vec::new();
            for y in 0..400 {
                for x in 0..160 {
                    let value = if y < 60 {
                        20
                    } else if y >= 340 {
                        // 模拟视频压缩噪声和导航栏中的轻微动画。
                        if (350..365).contains(&y) {
                            30 + (i % 3) as u8
                        } else {
                            30
                        }
                    } else {
                        20 + ((x * 3 + (y + i * 13) * 7) % 150) as u8
                    };
                    pixels.extend([value; 3]);
                }
            }
            RgbFrame::new(160, 400, pixels).unwrap()
        })
        .collect();
    let (top, bottom) = detect_fixed_bands(&frames);
    assert!((60.0..=70.0).contains(&(top * 400.0)));
    assert!((60.0..=70.0).contains(&(bottom * 400.0)));
}

/// 三帧完全相同（静止视频）时，识别结果应为 (0,0)，即不裁剪、保留整帧。
#[test]
/// 入参：无；由 Rust 测试运行器调用，场景数据在测试体内准备。
/// 返回值：无；正常执行至末尾表示本场景通过。
/// 异常：测试准备、业务调用或断言中的 panic 会使测试失败，不作为生产错误返回。
/// 注意事项：本方法仅验证注释所述场景；涉及的环境和资源按测试体中的方式初始化与清理。
fn stationary_probe_keeps_full_frame() {
    let frame = RgbFrame::new(64, 128, vec![20; 64 * 128 * 3]).unwrap();
    assert_eq!(
        detect_fixed_bands(&[frame.clone(), frame.clone(), frame]),
        (0.0, 0.0)
    );
}
