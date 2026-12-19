use crate::error::VeilError;
use crate::file_ops::*;
use std::fs;
use std::io::Write;
use tempfile::TempDir;

/// 验证取消发生在块边界：写到第 1 块密文后被取消，不再读第 2 块。
#[test]
/// 入参：无；由 Rust 测试运行器调用，场景数据在测试体内准备。
/// 返回值：无；正常执行至末尾表示本场景通过。
/// 异常：测试准备、业务调用或断言中的 panic 会使测试失败，不作为生产错误返回。
/// 注意事项：本方法仅验证注释所述场景；涉及的环境和资源按测试体中的方式初始化与清理。
fn cancellation_stops_encryption_at_a_chunk_boundary() {
    // 写入包装器：每写入一次就请求取消，模拟用户中途取消。
    /// 取消边界测试写入器：只累计模拟密文输出并请求取消，不创建真实文件。
    /// progress 指向被测任务，written 用于确认只写出预期分块。
    struct CancelAfterWrite {
        /// 需要在首次模拟写入后请求取消的任务状态。
        progress: crate::progress::Progress,
        /// 已接受的模拟密文字节数，供测试核对块边界。
        written: usize,
    }
    impl Write for CancelAfterWrite {
        /// 功能：模拟密文写出第一块后用户请求取消，验证加密流程的停止边界。
        /// 入参：self 为测试写入器；bytes 为本次待写出的密文字节。
        /// 返回值：返回 bytes.len()，表示测试接受整段数据，同时累计 written。
        /// 异常：取消请求未被接受时 assert! 使测试失败。
        /// 注意事项：只用于单元测试，不会将 bytes 实际落盘。
        fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
            self.written += bytes.len();
            // 写完这一块密文后立刻请求取消
            assert!(self.progress.request_cancel());
            Ok(bytes.len())
        }
        /// 功能：满足取消测试写入器的刷新接口，不引入真实磁盘操作。
        /// 入参：self 为 CancelAfterWrite 测试对象。
        /// 返回值：始终返回 Ok(())。
        /// 异常：没有主动失败分支。
        /// 注意事项：这是测试替身的空刷新，不说明生产写入端的刷新语义。
        fn flush(&mut self) -> std::io::Result<()> {
            Ok(())
        }
    }
    let progress = crate::progress::Progress::default();
    let _scope = progress.begin(crate::protocol::Operation::Import);
    crate::progress::start(Some((CHUNK_SIZE * 2) as u64));
    // 输入两块明文；写入器会在第一块密文落盘后触发取消
    let mut input = std::io::Cursor::new(vec![7; CHUNK_SIZE * 2]);
    let mut output = CancelAfterWrite {
        progress: progress.clone(),
        written: 0,
    };
    assert!(matches!(
        encrypt_reader(
            &mut input,
            &mut output,
            &[1; 32],
            &[2; 12],
            (CHUNK_SIZE * 2) as u64
        ),
        Err(VeilError::Cancelled)
    ));
    // 恰好写出 1 块（明文 + 标签），第 2 块未被读取
    assert_eq!(output.written, CHUNK_SIZE + TAG_LEN);
}

/// 验证进度以明文为口径统计：加密和解密都按明文大小推进。
#[test]
/// 入参：无；由 Rust 测试运行器调用，场景数据在测试体内准备。
/// 返回值：无；正常执行至末尾表示本场景通过。
/// 异常：测试准备、业务调用或断言中的 panic 会使测试失败，不作为生产错误返回。
/// 注意事项：本方法仅验证注释所述场景；涉及的环境和资源按测试体中的方式初始化与清理。
fn transfer_progress_counts_plaintext_for_encryption_and_decryption() {
    let root = TempDir::new().unwrap();
    let input = root.path().join("input");
    let encrypted = root.path().join("encrypted");
    let output = root.path().join("output");
    let size = CHUNK_SIZE + 37;
    fs::write(&input, vec![42; size]).unwrap();
    let progress = crate::progress::Progress::default();
    {
        // 加密场景：进度应推进到全部明文大小
        let _scope = progress.begin(crate::protocol::Operation::Import);
        crate::progress::start(Some(size as u64));
        encrypt_file_streaming(&input, &encrypted, &[1; 32], &[2; 12]).unwrap();
        assert_eq!(progress.snapshot().processed_bytes, size as u64);
    }
    {
        // 解密场景：进度同样以明文为口径
        let _scope = progress.begin(crate::protocol::Operation::Export);
        crate::progress::start(Some(size as u64));
        decrypt_file_streaming(&encrypted, &output, &[1; 32], &[2; 12], size as u64).unwrap();
        assert_eq!(progress.snapshot().processed_bytes, size as u64);
    }
    // 解密结果与原文逐字节一致
    assert_eq!(fs::read(input).unwrap(), fs::read(output).unwrap());
}

/// 功能：构造同时覆盖完整分块和不足一块尾部的可复现明文样本。
/// 入参：无。
/// 返回值：`Vec<u8>`，长度为两个 CHUNK_SIZE 加 123，内容按位置模 251 生成，恰好跨三个块。
/// 异常：不返回业务错误，分配仍依赖测试进程可用内存。
/// 注意事项：仅是确定性测试内容，不是安全随机数据；用于逐字节比对和末块边界验证。
fn multi_chunk_plaintext() -> Vec<u8> {
    let length = CHUNK_SIZE * 2 + 123;
    // 循环取模生成可复现的内容，长度跨 3 个分块（末块 123 字节）
    (0..length).map(|index| (index % 251) as u8).collect()
}

/// 验证多分块文件的流式加密和解密。
#[test]
/// 入参：无；由 Rust 测试运行器调用，场景数据在测试体内准备。
/// 返回值：无；正常执行至末尾表示本场景通过。
/// 异常：测试准备、业务调用或断言中的 panic 会使测试失败，不作为生产错误返回。
/// 注意事项：本方法仅验证注释所述场景；涉及的环境和资源按测试体中的方式初始化与清理。
fn streaming_roundtrip_multiple_chunks() {
    let temp_dir = TempDir::new().unwrap();
    let plaintext_path = temp_dir.path().join("plain.bin");
    let encrypted_path = temp_dir.path().join("cipher.enc");
    let restored_path = temp_dir.path().join("restored.bin");
    let plaintext = multi_chunk_plaintext();
    fs::write(&plaintext_path, &plaintext).unwrap();

    let key = [7u8; DATA_KEY_LEN];
    let nonce = generate_base_nonce();
    // 加密 → 解密，往返后必须逐字节一致
    encrypt_file_streaming(&plaintext_path, &encrypted_path, &key, &nonce).unwrap();
    decrypt_file_streaming(
        &encrypted_path,
        &restored_path,
        &key,
        &nonce,
        plaintext.len() as u64,
    )
    .unwrap();

    assert_eq!(fs::read(restored_path).unwrap(), plaintext);
}

/// 验证旧密文可以直接流式重写为新密钥密文。
#[test]
/// 入参：无；由 Rust 测试运行器调用，场景数据在测试体内准备。
/// 返回值：无；正常执行至末尾表示本场景通过。
/// 异常：测试准备、业务调用或断言中的 panic 会使测试失败，不作为生产错误返回。
/// 注意事项：本方法仅验证注释所述场景；涉及的环境和资源按测试体中的方式初始化与清理。
fn streaming_rewrite_switches_data_key() {
    let temp_dir = TempDir::new().unwrap();
    let plaintext_path = temp_dir.path().join("plain.bin");
    let old_encrypted_path = temp_dir.path().join("old.enc");
    let new_encrypted_path = temp_dir.path().join("new.enc");
    let restored_path = temp_dir.path().join("restored.bin");
    let plaintext = multi_chunk_plaintext();
    fs::write(&plaintext_path, &plaintext).unwrap();

    let old_key = [3u8; DATA_KEY_LEN];
    let new_key = [9u8; DATA_KEY_LEN];
    let old_nonce = generate_base_nonce();
    let new_nonce = generate_base_nonce();
    // 先用旧密钥加密出旧密文；探测函数应命中第 2 把（索引 1）
    encrypt_file_streaming(&plaintext_path, &old_encrypted_path, &old_key, &old_nonce).unwrap();
    assert_eq!(
        detect_key_index(
            &old_encrypted_path,
            &[new_key, old_key],
            &old_nonce,
            plaintext.len() as u64,
        )
        .unwrap(),
        1
    );

    // 旧密文 → 新密文单遍重写；新密文应命中第 1 把（索引 0）
    rewrite_file_streaming(
        &old_key,
        &new_key,
        &old_encrypted_path,
        &new_encrypted_path,
        &old_nonce,
        &new_nonce,
        plaintext.len() as u64,
    )
    .unwrap();
    assert_eq!(
        detect_key_index(
            &new_encrypted_path,
            &[new_key, old_key],
            &new_nonce,
            plaintext.len() as u64,
        )
        .unwrap(),
        0
    );

    // 新密钥可直接解密出原文
    decrypt_file_streaming(
        &new_encrypted_path,
        &restored_path,
        &new_key,
        &new_nonce,
        plaintext.len() as u64,
    )
    .unwrap();
    assert_eq!(fs::read(restored_path).unwrap(), plaintext);
}

/// 验证篡改任意分块都会导致认证失败。
#[test]
/// 入参：无；由 Rust 测试运行器调用，场景数据在测试体内准备。
/// 返回值：无；正常执行至末尾表示本场景通过。
/// 异常：测试准备、业务调用或断言中的 panic 会使测试失败，不作为生产错误返回。
/// 注意事项：本方法仅验证注释所述场景；涉及的环境和资源按测试体中的方式初始化与清理。
fn streaming_decrypt_rejects_tampered_chunk() {
    let temp_dir = TempDir::new().unwrap();
    let plaintext_path = temp_dir.path().join("plain.bin");
    let encrypted_path = temp_dir.path().join("cipher.enc");
    let restored_path = temp_dir.path().join("restored.bin");
    let plaintext = multi_chunk_plaintext();
    fs::write(&plaintext_path, &plaintext).unwrap();

    let key = [5u8; DATA_KEY_LEN];
    let nonce = generate_base_nonce();
    encrypt_file_streaming(&plaintext_path, &encrypted_path, &key, &nonce).unwrap();

    // 翻转第 2 块密文中的 1 个字节（跳过第 1 块的密文 + 标签后再偏移 10）
    let mut encrypted = fs::read(&encrypted_path).unwrap();
    let tamper_offset = CHUNK_SIZE + TAG_LEN + 10;
    encrypted[tamper_offset] ^= 0xff;
    fs::write(&encrypted_path, encrypted).unwrap();

    // 解密必须失败（认证标签不匹配），且不留下部分明文目标
    assert!(
        decrypt_file_streaming(
            &encrypted_path,
            &restored_path,
            &key,
            &nonce,
            plaintext.len() as u64,
        )
        .is_err()
    );
    assert!(!restored_path.exists());
}
