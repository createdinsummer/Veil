//! 在独立测试目标中编译库模块，让用例可以访问 crate 内部接口。
#[path = "../src/lib.rs"]
pub mod core_impl;
pub(crate) use core_impl::*;

mod unit {
    mod database_pool_tests;
    mod database_tests;
    mod execution {
        mod process_tests;
    }
    mod execution_tests;
    mod file_ops_tests;
    mod fsutil_exclusive_publish_tests;
    mod fsutil_tests;
    mod jsonc_tests;
    mod kdf_tests;
    mod mime_tests;
    mod progress_tests;
    mod protocol {
        mod operation_tests;
        mod phase_tests;
    }
    mod queue_listener_tests;
    mod queue_tests;
    mod temp_tests;
    mod version_tests;
    mod volume_tests;
}
