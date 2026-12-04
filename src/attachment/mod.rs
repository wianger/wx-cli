//! 聊天附件提取链路（图片 / 视频 / 语音 / 文件本体的本地解码）
//!
//! 整条链：
//!   message_N.db (Msg_<md5>) → message_resource.db (ChatName2Id + MessageResourceInfo)
//!     → packed_info protobuf md5 提取 → xwechat_files/<wxid>/msg/attach/.../Img/<md5>[_t|_h].dat
//!     → V2 解码（AES + XOR）→ 写出实际图片
//!
//! 模块切分：
//! - `attachment_id`：跨 IPC / CLI 的不透明 ID（base64url(json)）
//! - `resolver`：从 `attachment_id` 反查 message_resource.db，定位本地 .dat
//! - `decoder`：图片解码
//! - `image_key`：V2 image AES key 提取（macOS / Windows）

pub mod attachment_id;
pub mod decoder;
pub mod resolver;
#[cfg_attr(target_os = "linux", allow(dead_code))] // Linux 上还不支持提取图片密钥
pub mod image_key;

pub use attachment_id::{AttachmentId, AttachmentKind};
