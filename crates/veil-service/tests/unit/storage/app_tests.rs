use crate::storage::app::*;
use std::path::Path;

/// 功能：验证iOS 空间路径重绑：只接受本应用默认空间形状的迁移。
/// 入参：无；测试自行构造空间、设置或路径样本。
/// 返回值：无；所有断言通过即场景验证成功。
/// 异常：准备数据或调用失败、断言不符时 panic，使测试失败。
/// 注意事项：用于验证本场景边界，不代表其他设置或路径形状也被接受。
#[test]
fn ios_space_relocation_only_accepts_own_default_space() {
    let id = "aab695cd-3e2c-48d6-9d27-e2ec6770db17";
    let old = format!(
        "/private/var/mobile/Containers/Data/Application/62291DE1-522B-499F-A6A5-E8344D5B3A8C/Library/Application Support/Veil/spaces/{id}"
    );
    let root = Path::new(
        "/private/var/mobile/Containers/Data/Application/9DA3F8B1-D6DA-4804-936F-D85706175424/Library/Application Support/Veil",
    );
    assert_eq!(
        ios_relocated_space_path(Path::new(&old), root, id),
        Some(root.join("spaces").join(id))
    );
    assert_eq!(
        ios_relocated_space_path(Path::new(&old), root, "not-an-id"),
        None
    );
    assert_eq!(
        ios_relocated_space_path(Path::new(&old.replace("/spaces/", "/other/")), root, id),
        None
    );
    assert_eq!(
        ios_relocated_space_path(Path::new(&old), Path::new("/tmp/other"), id),
        None
    );
    assert_eq!(
        ios_relocated_space_path(&root.join("spaces").join(id), root, id),
        None
    );
}
