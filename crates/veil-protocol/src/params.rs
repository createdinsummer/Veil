//! 本机独立路由的请求参数和路径。Rust 客户端与处理函数共用，不含业务分发表。
//! JSON 必须是对象；无参请求传空对象，选择器、计划和定位信息只在对应端点解释。
use crate::{Direction, SessionImportResolution, command::HintKind};
use serde::{Deserialize, Serialize};
use std::path::PathBuf;
use zeroize::Zeroize;

/// 线上仍是 JSON 字符串。临时副本离开作用域时清零，无 Debug 或 Display 实现。
#[derive(Serialize, Deserialize)]
#[serde(transparent)]
pub struct Password(String);
impl Drop for Password {
    fn drop(&mut self) {
        self.0.zeroize();
    }
}
impl From<&str> for Password {
    fn from(s: &str) -> Self {
        Self(s.into())
    }
}
impl std::ops::Deref for Password {
    type Target = str;
    fn deref(&self) -> &str {
        &self.0
    }
}
impl Password {
    /// 将缓冲所有权移交需要保存口令的会话，不额外复制。
    pub fn into_string(mut self) -> String {
        std::mem::take(&mut self.0)
    }
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Empty {}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Id {
    pub id: String,
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CreateSpace {
    pub name: String,
    pub path: Option<PathBuf>,
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Selector {
    pub selector: String,
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RegisterContainer {
    pub directory: PathBuf,
    pub password: Password,
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CreateContainer {
    pub space: String,
    pub name: String,
    pub password: Password,
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PrepareCreate {
    pub target: String,
    pub link_output: Option<String>,
    pub work_name: Option<String>,
    pub work_root: Option<PathBuf>,
    pub dedicated: bool,
    pub portable: bool,
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Credentials {
    pub id: String,
    pub password: Password,
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct OpenContainer {
    pub path: String,
    pub password: Password,
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ValidatePassword {
    pub password: Password,
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ChangePassword {
    pub id: String,
    pub password: Password,
    pub new: Password,
    pub full: bool,
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct LogicalPath {
    pub id: String,
    pub password: Password,
    pub path: String,
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CreateDirectory {
    pub directory: String,
    pub name: String,
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ImportFiles {
    pub sources: Vec<String>,
    pub directory: String,
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ImportMapped {
    pub id: String,
    pub password: Password,
    pub source: PathBuf,
    pub destination: Option<String>,
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ExportFile {
    pub name: String,
    pub destination: String,
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ExportFiles {
    pub names: Vec<String>,
    pub destination: String,
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ExportMapped {
    pub id: String,
    pub password: Password,
    pub name: String,
    pub destination: PathBuf,
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct MovePath {
    pub id: String,
    pub password: Password,
    pub from: String,
    pub to: String,
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Conflicts {
    pub direction: Direction,
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ResolveConflicts {
    pub direction: Direction,
    pub id: String,
    pub resolutions: Vec<SessionImportResolution>,
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Pack {
    pub destination: String,
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PreparePack {
    pub selector: String,
    pub output: Option<String>,
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Unpack {
    pub path: String,
    pub space: String,
    pub password: Password,
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PrepareUnpack {
    pub package_path: String,
    pub name: Option<String>,
    pub work_name: Option<String>,
    pub link_output: Option<String>,
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PrepareLink {
    pub target: String,
    pub output: Option<PathBuf>,
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Key {
    pub key: String,
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SetPreference {
    pub key: String,
    pub value: serde_json::Value,
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct EffectiveHintLevel {
    pub override_value: Option<String>,
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SetHintLevel {
    pub level: String,
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ShouldShowHint {
    pub kind: HintKind,
    pub override_value: Option<String>,
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ExportLogs {
    pub destination: PathBuf,
}

/// 会话使用 name，已定位容器使用 id、password、path。两种对象都拒绝额外字段。
#[derive(Serialize, Deserialize)]
#[serde(untagged, deny_unknown_fields)]
pub enum Delete {
    Session { name: String },
    Mapped(LogicalPath),
}

pub const SPACE_LIST: &str = "/v1/space/list";
pub const SPACE_CREATE: &str = "/v1/space/create";
pub const SPACE_SET_DEFAULT: &str = "/v1/space/set_default";
pub const SPACE_DELETE: &str = "/v1/space/delete";
pub const SPACE_DELETE_RECORD: &str = "/v1/space/delete_record";

pub const CONTAINER_RECENT: &str = "/v1/container/recent";
pub const CONTAINER_RESOLVE: &str = "/v1/container/resolve";
pub const CONTAINER_RESOLVE_PREPARE: &str = "/v1/container/resolve/prepare";
pub const CONTAINER_REGISTER: &str = "/v1/container/register";
pub const CONTAINER_CREATE: &str = "/v1/container/create";
pub const CONTAINER_CREATE_PREPARE: &str = "/v1/container/create/prepare";
pub const CONTAINER_CREATE_COMMIT: &str = "/v1/container/create/commit";
pub const CONTAINER_OPEN: &str = "/v1/container/open";
pub const CONTAINER_LOCK: &str = "/v1/container/lock";
pub const CONTAINER_REFRESH: &str = "/v1/container/refresh";
pub const CONTAINER_INFO: &str = "/v1/container/info";
pub const CONTAINER_METADATA: &str = "/v1/container/metadata";
pub const CONTAINER_VALIDATE_PASSWORD: &str = "/v1/container/validate_password";
pub const CONTAINER_CHANGE_PASSWORD: &str = "/v1/container/change_password";
pub const CONTAINER_DELETE: &str = "/v1/container/delete";

pub const FILE_LIST: &str = "/v1/file/list";
pub const FILE_EXISTS: &str = "/v1/file/exists";
pub const FILE_CREATE_DIRECTORY: &str = "/v1/file/create_directory";
pub const FILE_IMPORT: &str = "/v1/file/import";
pub const FILE_IMPORT_STREAM: &str = "/v1/file/import/stream";
pub const FILE_IMPORT_MAPPED: &str = "/v1/file/import/mapped";
pub const FILE_EXPORT: &str = "/v1/file/export";
pub const FILE_EXPORT_STREAM: &str = "/v1/file/export/stream";
pub const FILE_EXPORT_MAPPED: &str = "/v1/file/export/mapped";
pub const FILE_PREVIEW: &str = "/v1/file/preview";
pub const FILE_PREVIEW_EXPORT: &str = "/v1/file/preview/export";
pub const FILE_DELETE: &str = "/v1/file/delete";
pub const FILE_MOVE: &str = "/v1/file/move";

pub const TRANSFER_PROGRESS: &str = "/v1/transfer/progress";
pub const TRANSFER_CANCEL: &str = "/v1/transfer/cancel";
pub const TRANSFER_CONFLICTS: &str = "/v1/transfer/conflicts";
pub const TRANSFER_RESOLVE_CONFLICTS: &str = "/v1/transfer/resolve_conflicts";

pub const PACKAGE_PACK: &str = "/v1/package/pack";
pub const PACKAGE_PACK_PREPARE: &str = "/v1/package/pack/prepare";
pub const PACKAGE_PACK_COMMIT: &str = "/v1/package/pack/commit";
pub const PACKAGE_UNPACK: &str = "/v1/package/unpack";
pub const PACKAGE_UNPACK_PREPARE: &str = "/v1/package/unpack/prepare";
pub const PACKAGE_UNPACK_COMMIT: &str = "/v1/package/unpack/commit";

pub const LINK_CREATE_PREPARE: &str = "/v1/link/create/prepare";
pub const LINK_CREATE_COMMIT: &str = "/v1/link/create/commit";

pub const SETTINGS_GET: &str = "/v1/settings/get";
pub const SETTINGS_SET: &str = "/v1/settings/set";
pub const SETTINGS_SYSTEM: &str = "/v1/settings/system";
pub const SETTINGS_SUMMARY: &str = "/v1/settings/summary";
pub const SETTINGS_PATH: &str = "/v1/settings/path";
pub const SETTINGS_HINT_LEVEL_GET: &str = "/v1/settings/hint_level/get";
pub const SETTINGS_HINT_LEVEL_SET: &str = "/v1/settings/hint_level/set";
pub const SETTINGS_SHOULD_SHOW_HINT: &str = "/v1/settings/should_show_hint";

pub const DIAGNOSTICS_EXPORT_LOGS: &str = "/v1/diagnostics/export_logs";

/// 独立容器会话。仍需端点 Bearer，后续请求通过请求头选择会话。
pub const SESSION_OPEN: &str = "/v1/session/open";
pub const SESSION_CREATE: &str = "/v1/session/create";
pub const SESSION_HEADER: &str = "x-veil-session";
