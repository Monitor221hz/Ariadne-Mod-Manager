use camino::Utf8PathBuf;

use bitflags::bitflags;
bitflags! {
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
    pub struct Capabilities : u8
    {
        const NONE = 0;
        const IN_PLACE_MOUNT = 0x1;
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OutputRule {
    pub image: String,
    pub output_dir: Utf8PathBuf,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct VirtualSettings {
    pub copy_up: bool,
    pub mount_point: Utf8PathBuf,
    pub output_rules: Vec<OutputRule>,
    pub in_place_path: Option<Utf8PathBuf>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DiskEntry {
    pub path: Utf8PathBuf,
}

pub const WHITEOUT_EXT: &str = "snip";
