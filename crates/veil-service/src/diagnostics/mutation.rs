//! 删除跨越文件系统和 SQLite，保留失败阶段供调用方核对已落盘的变更。
use crate::error::VeilError;

/// 为已进入变更阶段但失败的删除操作记录排查线索。
/// 入参：operation（&'static str）为固定操作标签；identity（&str）为业务 ID；phase（`Option<&'static str>`）为进入的阶段；result（&`Result<T, VeilError>`）为原业务结果。
/// 返回值：无；仅当有阶段且结果为 Err 时记录日志。
/// 异常：无错误返回，不改写原业务结果。
/// 注意事项：不恢复文件或登记，也不判断确切完成程度；日志在内部操作资源释放后写出，阶段代表尝试点。
pub(crate) fn diagnose_partial_mutation<T>(
    operation: &'static str,
    identity: &str,
    phase: Option<&'static str>,
    result: &Result<T, VeilError>,
) {
    if let (Some(phase), Err(error)) = (phase, result) {
        use veil_core::logging::{self, Field, Level};
        logging::failure(
            Level::Error,
            "service",
            operation,
            "STORAGE_MUTATION_INCOMPLETE",
            error,
            &[
                ("resource", Field::Resource(identity)),
                ("phase", Field::Label(phase)),
                ("outcome", Field::Label("verify_storage_and_registration")),
            ],
        );
    }
}
