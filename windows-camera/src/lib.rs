//! Common contract between the host process and the Frame Server COM DLL.
//! The source only sees decoded NV12, never network or compressed input.
#![cfg(windows)]
use windows::core::{GUID, PCWSTR, w};

pub const CLASS: GUID = GUID::from_u128(0xebfe1e4a_f941_4187_a1f3_cc7a78e0f19c);
pub const CLASS_NAME: PCWSTR = w!("{EBFE1E4A-F941-4187-A1F3-CC7A78E0F19C}");
pub const PIPE_ID: GUID = GUID::from_u128(0x241c38ed_eabb_402d_bc5c_de93b05205b1);
pub const HEIGHT: GUID = GUID::from_u128(0x7c454003_7bc8_4aad_9275_8c0976fb1415);
pub const FPS: u32 = 24;
pub const DURATION: i64 = 10_000_000 / FPS as i64;

pub fn pipe_name(id: GUID) -> String {
    format!(r"\\.\pipe\KuKuCamera-{:032x}", id.to_u128())
}

#[derive(Debug, Copy, Clone, PartialEq, Eq)]
pub struct Format {
    pub width: u32,
    pub height: u32,
}
impl Format {
    pub fn new(height: u32) -> Option<Self> {
        match height {
            720 | 1080 => Some(Self {
                width: height * 16 / 9,
                height,
            }),
            _ => None,
        }
    }
    pub fn bytes(self) -> usize {
        (self.width * self.height * 3 / 2) as usize
    }
    pub fn size(self) -> u64 {
        ((self.width as u64) << 32) | self.height as u64
    }
}

#[cfg(feature = "source")]
mod source;
