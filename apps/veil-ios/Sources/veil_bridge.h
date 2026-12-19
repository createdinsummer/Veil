#ifndef VEIL_BRIDGE_H
#define VEIL_BRIDGE_H
/*
 * iOS Swift 应用与 Rust Veil 服务之间的 C ABI 声明。
 * 所属模块：原生启动与诊断。容器业务、进度、取消和日志导出统一走本机协议。
 * 保留端点生命周期和同步日志写入/刷新，确保通信失败时仍能记录诊断。
 */
#include <stddef.h>
#include <stdint.h>

/* 端点缓冲：data 为字节地址，length 为字节数，kind 为结果类型。 */
typedef struct { uint8_t *data; size_t length; uint32_t kind; } VeilBuffer;

/* 本机 HTTP 服务。每个句柄独占一个会话池和端点凭证。 */
typedef struct VeilHttpServer VeilHttpServer;
/* 启动仅监听回环地址的独立实例，失败返回 NULL；移动端先配置应用数据目录。 */
VeilHttpServer *veil_http_start(void);
/* 取得 kind=0 的 {address, token} 或 kind=1 错误；复制后归还缓冲，凭证不得记录或持久化。 */
VeilBuffer veil_http_endpoint(const VeilHttpServer *server);
/* 同步停止并释放，只能调用一次，不得与端点读取并发；在后台线程等待任务退出。 */
void veil_http_stop(VeilHttpServer *server);

/* 设置 iOS 沙盒内的应用数据目录；应在创建服务客户端前调用，返回是否设置成功。 */
// 功能：在初始化客户端或使用应用数据库前指定持久化目录；path 为 NUL 终止 UTF-8 路径字符串，不可 NULL。
// 返回 true 表示配置成功；NULL、非 UTF-8 或服务配置失败为 false；非法非空地址不可恢复。
// 注意：本调用没有 panic 捕获；只借用字符串，服务保存路径值，不能与字符串释放/修改并发。
_Bool veil_configure_app_data_dir(const char *path);
/* 记录 Swift 侧错误，参数提供错误类别、源位置、系统错误码和可读说明。 */
// 功能：提交客户端诊断；category 为 u32 分类码，source 为来源 C 字符串，line 为行号，native_code 为系统数值码，message 为描述。
// 返回 void；source/message 可 NULL，其他指针须可读且 NUL 终止，非 UTF-8 使用占位；可展开 panic 被忽略。
// 注意：调用方须先过滤敏感正文，接口不反馈持久化结果，字符串在调用结束前不可释放或修改。
void veil_log_client_error(uint32_t category, const char *source, uint32_t line, int64_t native_code, const char *message);
/* 尽力刷新异步日志，失败不会经此接口返回。 */
// 功能：请求刷新日志队列；入参无；返回 void，底层错误和可展开 panic 不向调用方报告。
// 注意：同步等待不等于物理磁盘 fsync，也不保证所有历史日志落盘。
void veil_logs_flush(void);
/* 释放由其他桥接函数返回的数据缓冲区。 */
// 功能：清零并释放本库返回的原始载荷；buffer 的 data/length 须保持返回原值，NULL data 无操作；返回 void。
// 异常：伪造地址/长度、重复释放属于未定义行为；注意：只归还一次且不能与读取并发，不清理调用方已复制的 Data 或预览文件。
void veil_buffer_free(VeilBuffer buffer);
#endif
