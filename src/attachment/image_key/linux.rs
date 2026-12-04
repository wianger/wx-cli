use anyhow::{bail, Result};

use super::{ImageKeyMaterial, ImageKeyProvider};

pub struct LinuxImageKeyProvider;

impl ImageKeyProvider for LinuxImageKeyProvider {
    fn get_key(&self, _wxid: &str) -> Result<ImageKeyMaterial> {
        bail!("Linux 上还不支持提取图片密钥")
    }
}
