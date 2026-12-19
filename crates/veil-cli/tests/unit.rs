//! 在独立测试目标中编译库模块，让用例可以访问 crate 内部接口。
#[path = "../src/lib.rs"]
pub mod cli;
pub(crate) use cli::*;

mod unit {
    mod commands_tests;
    mod output_encoding_tests;
}
