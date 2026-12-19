//! 在独立测试目标中编译库模块，让用例可以访问 crate 内部接口。
#[path = "../src/lib.rs"]
pub mod service;
pub(crate) use service::*;
use unit::{session::test_support as session_support, storage::app_test_support::tempdir};

mod unit {
    mod container {
        mod copy_tests;
        mod create_session_tests;
        mod create_tests;
        mod delete_tests;
        mod recent_tests;
        mod unregister_tests;
    }
    mod directory_cache_tests;
    mod execution {
        mod transport_tests;
    }
    mod file {
        mod export_command_tests;
        mod export_session_tests;
        mod import_cancellation_tests;
        mod import_command_tests;
        mod import_session_tests;
        mod import_test_support;
        mod preview_session_tests;
    }
    mod import_pipeline_tests;
    mod link {
        mod model_tests;
    }
    mod package {
        mod unpack_tests;
    }
    pub(super) mod session {
        mod pool_tests;
        pub(crate) mod test_support;
    }
    mod settings {
        mod set_tests;
        mod system_tests;
    }
    mod space {
        mod create_tests;
        mod delete_record_tests;
        mod delete_tests;
        mod rename_tests;
        mod set_default_tests;
    }
    pub(super) mod storage {
        pub(crate) mod app_test_support;
        mod app_tests;
    }
    mod transfer {
        mod resolve_conflicts_tests;
    }
    mod veil_ops_reclaim_tests;
    mod work_tests;
    mod workflow_tests;
}
