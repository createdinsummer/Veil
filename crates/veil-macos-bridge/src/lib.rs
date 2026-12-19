//! macOS / iOS 共用 C ABI，负责应用数据目录、HTTP 服务生命周期和原生日志。
//! 业务请求通过本机 HTTP 路由发送。Swift 使用 veil_buffer_free 归还返回缓冲区。
mod http;
pub use http::{veil_http_endpoint, veil_http_start, veil_http_stop};

use std::{
    panic::{AssertUnwindSafe, catch_unwind},
    ptr,
};
use zeroize::Zeroize;

/// kind 为 0 时是 JSON，为 1 时是 UTF-8 错误文本。
/// 所有返回缓冲区均由 veil_buffer_free 释放，调用方不可自行 free。
/// 业务定位：原生 C 接口返回一段带类型的字节缓冲。
/// 数据说明：data 指向本库在 Rust 堆上分配的缓冲区；length 为其字节数；
/// kind 标识内容形态，Swift 按 kind 决定如何解析。
#[repr(C)]
pub struct VeilBuffer {
    /// 缓冲区首地址；由本库分配，Swift 只读，最终必须交回 veil_buffer_free。
    pub data: *mut u8,
    /// 缓冲区字节数。
    pub length: usize,
    /// 内容类型编码：0=JSON，1=错误文本。
    pub kind: u32,
}

impl VeilBuffer {
    /// 把Rust字节载荷所有权交给跨语言调用方，等待显式归还。
    /// 入参：bytes（`Vec<u8>`）为JSON或错误文本；kind（u32）为约定类型0或1，函数不校验。
    /// 返回值：VeilBuffer，data/length对应Box切片，空载荷长度为0仍须按原值归还。
    /// 异常：无Result；内存分配失败可能中止进程。
    /// 注意事项：转Box切片后forget，调用方不释放会泄漏；不得用C free或改长度，只能一次veil_buffer_free。
    fn new(bytes: Vec<u8>, kind: u32) -> Self {
        let mut bytes = bytes.into_boxed_slice();
        let result = Self {
            data: bytes.as_mut_ptr(),
            length: bytes.len(),
            kind,
        };
        std::mem::forget(bytes);
        result
    }
    /// 生成供Swift显示的UTF-8失败载荷。
    /// 入参：message（impl `Into<String>`）为错误文案。
    /// 返回值：kind=1的VeilBuffer。
    /// 异常：无Result，分配/转换自身失败不保证可恢复。
    /// 注意事项：不自动脱敏文案；调用方仍须归还缓冲区，错误载荷也适用相同所有权协议。
    fn error(message: impl Into<String>) -> Self {
        Self::new(message.into().into_bytes(), 1)
    }
}

/// 为后续本机应用库配置原生客户端沙盒目录。
/// 入参：path（*const c_char）为NUL结尾UTF-8路径，null直接拒绝。
/// 返回值：配置成功true；null、非UTF-8或服务配置失败false。
/// 异常：没有catch_unwind；无效非空指针属于未定义行为，不能靠false检测。
/// 注意事项：须在客户端初始化/应用库使用前完成；仅本次借用字符串，服务保存路径值，不保留C指针。
///
/// # Safety
/// 非空path必须指向本次调用全程可读、正确NUL终止的有效分配，不能与释放或写入并发。
#[unsafe(no_mangle)]
pub unsafe extern "C" fn veil_configure_app_data_dir(path: *const std::ffi::c_char) -> bool {
    if path.is_null() {
        veil_core::logging::error("bridge", "configure_directory", "INVALID_ARGUMENTS");
        return false;
    }
    // C 字符串 → &str 的转换：先按 NUL 结尾解析为 CStr，再校验 UTF-8。
    let Ok(path) = unsafe { std::ffi::CStr::from_ptr(path) }.to_str() else {
        veil_core::logging::error("bridge", "configure_directory", "INVALID_UTF8");
        return false;
    };
    match veil_service::storage::app::configure_app_data_dir(path.into()) {
        Ok(()) => true,
        Err(error) => {
            veil_core::logging::error_chain("bridge", "configure_directory", &error);
            false
        }
    }
}

/// 接收原生客户端错误上下文并交统一日志入口。
/// 入参：category（u32）为类别；source（*const c_char）为来源，可null；line（u32）为行号；native_code（i64）为原生码；message为描述，可null。
/// 返回值：无。
/// 异常：可展开panic由catch_unwind忽略；非UTF-8替换为占位，非法地址不在可恢复范围。
/// 注意事项：日志按核心规则处理，但任意来源/正文不能视作天然安全；不保证记录已落盘，也不反馈失败。
///
/// # Safety
/// 所有非空字符串指针须在调用全程有效、可读且NUL终止；不能并发修改或释放。
#[unsafe(no_mangle)]
pub unsafe extern "C" fn veil_log_client_error(
    category: u32,
    source: *const std::ffi::c_char,
    line: u32,
    native_code: i64,
    message: *const std::ffi::c_char,
) {
    // 日志函数也可能出错，用 catch_unwind 兜底：记录失败不影响客户端运行。
    let _ = catch_unwind(AssertUnwindSafe(|| {
        // 空指针与非法 UTF-8 都退化为占位文案，保证日志调用总能完成。
        let source = if source.is_null() {
            "client"
        } else {
            unsafe { std::ffi::CStr::from_ptr(source) }
                .to_str()
                .unwrap_or("client")
        };
        let message = if message.is_null() {
            "客户端异常"
        } else {
            unsafe { std::ffi::CStr::from_ptr(message) }
                .to_str()
                .unwrap_or("客户端异常")
        };
        veil_core::logging::client_error(category, source, line, native_code, message);
    }));
}

/// 在原生生命周期边界尽力等待日志队列刷新。
/// 入参：无。
/// 返回值：无，flush错误及捕获的panic忽略。
/// 异常：可展开panic被捕获，进程中止/非法内存等不由此恢复。
/// 注意事项：同步调用仍可能等待刷新超时；flush不是磁盘fsync，也不保证所有历史记录持久化。
#[unsafe(no_mangle)]
pub extern "C" fn veil_logs_flush() {
    let _ = catch_unwind(AssertUnwindSafe(|| {
        let _ = veil_core::logging::flush();
    }));
}

/// 把本桥接返回的原始载荷重建成Box切片，零化后释放。
/// 入参：buffer（VeilBuffer）按值传回，data/length须保持本库返回原值；null data无操作。
/// 返回值：无。
/// 异常：无catch_unwind；伪造长度/地址或重复释放属于未定义行为。
/// 注意事项：适用于本库的端点缓冲；仅清此载荷字节，不清Swift已经复制出的Data，也不删除预览文件。
///
/// # Safety
/// 非空data必须是尚未释放的本库Box切片首地址且length精确匹配；无其他线程继续读此内存，仅释放一次。
#[unsafe(no_mangle)]
pub unsafe extern "C" fn veil_buffer_free(buffer: VeilBuffer) {
    if !buffer.data.is_null() {
        let mut bytes =
            unsafe { Box::from_raw(ptr::slice_from_raw_parts_mut(buffer.data, buffer.length)) };
        bytes.zeroize();
    }
}

#[cfg(test)]
#[path = "../tests/unit/bridge_tests.rs"]
mod tests;
