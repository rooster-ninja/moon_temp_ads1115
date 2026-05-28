/// Flash-backed device configuration.
///
/// Stored in the `config` partition (offset 0x310000, 4 KB) as:
///   [magic: 4 B][length: 4 B LE][JSON payload: length B][zero-pad to word align]
///
/// To provision: erase the config partition with `espflash erase-region 0x310000 0x1000`,
/// then write a JSON blob with `espflash write-bin 0x310000 config.bin`
/// where config.bin is the 8-byte header + JSON bytes (see `Config::to_flash_bytes`).
use embedded_storage::nor_flash::{NorFlash, ReadNorFlash};
use heapless::String;
use serde::{Deserialize, Serialize};

pub const CONFIG_FLASH_OFFSET: u32 = 0x310000;
const MAGIC: [u8; 4] = [0xFA, 0x12, 0xC3, 0x7A];
const HEADER_SIZE: usize = 8; // 4 magic + 4 length
const MAX_JSON: usize = 512;
const SECTOR_SIZE: usize = 4096;

#[derive(Serialize, Deserialize, Clone, Debug)]
pub struct Config {
    pub wifi_ssid:  String<32>,
    pub wifi_pass:  String<64>,
    pub mqtt_host:  String<64>,
    pub mqtt_port:  u16,
    pub mqtt_user:  String<32>,
    pub mqtt_pass:  String<32>,
    pub device_id:  String<32>,
    pub offset_adc0: i16,
    pub offset_adc1: i16,
    pub offset_adc2: i16,
}

impl Default for Config {
    fn default() -> Self {
        Self {
            wifi_ssid:  String::new(),
            wifi_pass:  String::new(),
            mqtt_host:  String::new(),
            mqtt_port:  1883,
            mqtt_user:  String::new(),
            mqtt_pass:  String::new(),
            device_id:  String::new(),
            offset_adc0: 0,
            offset_adc1: 0,
            offset_adc2: 0,
        }
    }
}

/// Load config from the `config` flash partition. Returns `None` if not provisioned.
pub fn load<F: ReadNorFlash>(flash: &mut F) -> Option<Config> {
    let mut buf = [0u8; HEADER_SIZE + MAX_JSON];
    flash.read(CONFIG_FLASH_OFFSET, &mut buf).ok()?;

    if buf[..4] != MAGIC {
        return None;
    }

    let len = u32::from_le_bytes(buf[4..8].try_into().unwrap()) as usize;
    if len == 0 || len > MAX_JSON {
        return None;
    }

    let (cfg, _): (Config, _) = serde_json_core::from_slice(&buf[HEADER_SIZE..HEADER_SIZE + len]).ok()?;
    Some(cfg)
}

/// Erase and write config to the `config` flash partition.
pub fn save<F: NorFlash>(flash: &mut F, cfg: &Config) -> Result<(), F::Error> {
    let mut json_buf = [0u8; MAX_JSON];
    let json_len = serde_json_core::ser::to_slice(cfg, &mut json_buf)
        .expect("config JSON too large");

    flash.erase(CONFIG_FLASH_OFFSET, CONFIG_FLASH_OFFSET + SECTOR_SIZE as u32)?;

    let total = HEADER_SIZE + json_len;
    let aligned = (total + 3) & !3;
    let mut write_buf = [0xFFu8; HEADER_SIZE + MAX_JSON + 4];
    write_buf[..4].copy_from_slice(&MAGIC);
    write_buf[4..8].copy_from_slice(&(json_len as u32).to_le_bytes());
    write_buf[HEADER_SIZE..HEADER_SIZE + json_len].copy_from_slice(&json_buf[..json_len]);

    flash.write(CONFIG_FLASH_OFFSET, &write_buf[..aligned])
}

/// Build a ready-to-flash binary for use with `espflash write-bin`.
/// Returns the byte count written into `out`. `out` must be at least 520 bytes.
pub fn to_flash_bytes(cfg: &Config, out: &mut [u8]) -> usize {
    let mut json_buf = [0u8; MAX_JSON];
    let json_len = serde_json_core::ser::to_slice(cfg, &mut json_buf)
        .expect("config JSON too large");
    let total = HEADER_SIZE + json_len;
    let aligned = (total + 3) & !3;
    out[..4].copy_from_slice(&MAGIC);
    out[4..8].copy_from_slice(&(json_len as u32).to_le_bytes());
    out[HEADER_SIZE..HEADER_SIZE + json_len].copy_from_slice(&json_buf[..json_len]);
    aligned
}
