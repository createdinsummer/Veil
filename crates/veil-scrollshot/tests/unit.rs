//! 在独立测试目标中编译库模块，让用例可以访问 crate 内部接口。
#[path = "../src/lib.rs"]
pub mod scrollshot;
pub(crate) use scrollshot::*;

mod unit {
    mod frame_tests;
    mod matching_tests;
}
