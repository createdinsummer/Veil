//! 把内部元数据转换成展示视图。仅携带渲染需要的字段，不传递密钥。
use serde::Serialize;
use std::path::Path;
use veil_core::metadata::MetaData;

/// 容器展示快照（序列化为 camelCase JSON 交给客户端）：
/// 名称、ID、目录路径、创建时间、文件列表与目录列表。这是「某一时刻的
/// 一致展示副本」，不定义磁盘元数据格式，也不跨请求缓存目录树。
#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ContainerView {
    /// 容器展示名称。
    pub name: String,
    /// 容器稳定 ID。
    pub id: String,
    /// 容器目录路径。
    pub path: String,
    /// 容器原始创建时间。
    pub created_at: String,
    /// 文件列表（按名称排序的展示快照）。
    pub files: Vec<FileView>,
    /// 目录展示条目集合；每项DirectoryEntry含节点ID和逻辑路径，保留元数据输入顺序。
    pub directories: Vec<veil_core::metadata::DirectoryEntry>,
}

/// 单个文件的展示视图：身份、名称、明文大小、版本链长度、加密时间、
/// 分类与预览 MIME（按扩展名推断）。
#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub struct FileView {
    /// 文件稳定节点 ID（改名/移动/重加密不变）。
    pub id: String,
    /// 容器内部完整逻辑路径，不只是最后一级文件名。
    pub name: String,
    /// 明文大小（字节）。
    pub size: u64,
    /// 内容版本数（版本链长度）。
    pub version: usize,
    /// 当前密文生成时间。
    pub encrypted_at: String,
    /// 展示分类：photo/video/document/archive/other。
    pub category: &'static str,
    /// 支持内置预览时的 MIME 类型；不支持为 None。
    pub preview_mime: Option<&'static str>,
}

/// 将核心元数据转换为不含密钥的客户端列表视图。
/// 入参：path（&Path）为容器目录；metadata（&MetaData）为调用方读取的身份/文件/目录快照。
/// 返回值：ContainerView，文件每项FileView并按逻辑名称排序，目录列表按元数据原顺序复制。
/// 异常：无Result错误返回。
/// 注意事项：仅转换不查库，不保证传入元数据源于一致事务；非UTF-8路径采用有损显示。文件name为完整内部逻辑路径，version为链长度而非版本UUID。
pub(crate) fn container_view(path: &Path, metadata: &MetaData) -> ContainerView {
    let mut files: Vec<_> = metadata
        .files
        .iter()
        .map(|file| FileView {
            id: file.file_id.clone(),
            name: file.original_name.clone(),
            size: file.size,
            version: file.version_history.len(),
            encrypted_at: file.encrypted_at.clone(),
            category: file_kind(&file.original_name).0,
            preview_mime: file_kind(&file.original_name).1,
        })
        .collect();
    files.sort_by(|a, b| a.name.cmp(&b.name));
    ContainerView {
        name: metadata.veil_name.clone(),
        id: metadata.veil_id.clone(),
        path: path.to_string_lossy().into_owned(),
        created_at: metadata.created_at.clone(),
        files,
        directories: metadata.directories.clone(),
    }
}

/// 根据文件扩展名推导展示分类及允许的预览MIME。
/// 入参：name（&str）为文件名或内部路径，取最后扩展名并转ASCII小写。
/// 返回值：(&'static str, `Option<&'static str>`)，分类photo/video/document/archive/other；仅白名单格式有预览MIME。
/// 异常：无错误返回。
/// 注意事项：不读取文件内容、不验证真实格式，MIME仅为展示/预览路由提示；未识别或不可解析扩展名归other。
pub(crate) fn file_kind(name: &str) -> (&'static str, Option<&'static str>) {
    let ext = Path::new(name)
        .extension()
        .and_then(|value| value.to_str())
        .unwrap_or("")
        .to_ascii_lowercase();
    match ext.as_str() {
        "jpg" | "jpeg" => ("photo", Some("image/jpeg")),
        "png" => ("photo", Some("image/png")),
        "gif" => ("photo", Some("image/gif")),
        "webp" => ("photo", Some("image/webp")),
        "heic" | "bmp" | "tif" | "tiff" => ("photo", None),
        "mp4" | "m4v" => ("video", Some("video/mp4")),
        "webm" => ("video", Some("video/webm")),
        "mov" => ("video", Some("video/quicktime")),
        "avi" | "mkv" => ("video", None),
        "pdf" => ("document", Some("application/pdf")),
        "txt" | "md" | "csv" | "log" => ("document", Some("text/plain")),
        "doc" | "docx" | "xls" | "xlsx" | "ppt" | "pptx" => ("document", None),
        "zip" | "rar" | "7z" | "tar" | "gz" | "bz2" | "xz" => ("archive", None),
        _ => ("other", None),
    }
}
