//! moon_temp_ads1115 — ESP32-C3 async thermistor ADC reader
//!
//! Analog inputs   : ADS1115 ch0-ch2  via I2C, GPIO21=SDA / GPIO20=SCL
//! Transport       : WiFi → MQTT 3.1.1 (built-in minimal driver)
//! Config          : stored in `config` flash partition (0x310000, 4 KB)
//!
//! MQTT topics  ({id} = config.device_id):
//!   Subscribe  {id}/cmd          →  {"cmd":"SendData"}
//!   Subscribe  {id}/cmd          →  {"cmd":"ReadOffsets"}
//!   Subscribe  {id}/offset/cmd   →  {"adc":0,"offset":-50}
//!   Publish    {id}/data         ←  {"ch0":1234,"ch1":5678,"ch2":9012}
//!   Publish    {id}/offset/state ←  {"adc":0,"offset":-50}
//!   Publish    {id}/offset/state ←  {"offset_adc0":0,"offset_adc1":0,"offset_adc2":0}

#![no_std]
#![no_main]
#![feature(impl_trait_in_assoc_type)]

extern crate alloc;

use alloc::format;

use embassy_executor::Spawner;
use embassy_net::{
    Runner, Stack, StackResources,
    dns::DnsQueryType,
    tcp::TcpSocket,
};
use embassy_time::{Duration, Instant, Timer, with_timeout};
use embedded_hal_async::i2c::I2c;
use esp_alloc as _;
use esp_backtrace as _;
use esp_hal::{
    gpio::{Level, Output, OutputConfig, Pin},
    i2c::master::{Config as I2cConfig, I2c as HalI2c},
    interrupt::software::SoftwareInterruptControl,
    rng::Rng,
    timer::timg::TimerGroup,
};
use esp_radio::wifi::{
    Config as WifiConfig, ControllerConfig, Interface, WifiController,
    sta::StationConfig,
};
use esp_storage::FlashStorage;
use static_cell::StaticCell;

mod config;
mod mqtt_mini;
mod types;

use mqtt_mini::MiniMqtt;
use types::{AllOffsets, AnalogReading, CmdMessage, OffsetCommand};

// Required for the ESP-IDF bootloader to locate app metadata.
esp_bootloader_esp_idf::esp_app_desc!();

// ─── ADS1115 async driver ────────────────────────────────────────────────────
//
// ADS1115 is I2C-only (ADDR pin to GND → address 0x48).
//
// Config register (16-bit, written MSB first):
//   Bit 15    OS  = 1    start single-shot
//   Bits 14:12 MUX       100=AIN0/GND  101=AIN1/GND  110=AIN2/GND
//   Bits 11:9  PGA = 001 ±4.096 V full-scale
//   Bit 8      MODE= 1   single-shot
//   Bits 7:5   DR  = 100 128 SPS  (≈ 7.8 ms/conversion)
//   Bits 1:0   COMP_QUE=11 disable comparator
//
//   config_high = 1_MUX_001_1  →  ch0:0xC3  ch1:0xD3  ch2:0xE3
//   config_low  = 1000_0011    →  0x83

const ADS_ADDR: u8 = 0x48;
const CFG_HIGH: [u8; 3] = [0xC3, 0xD3, 0xE3];
const CFG_LOW: u8 = 0x83;

async fn ads_read_channel<I: I2c>(i2c: &mut I, ch: usize) -> i16 {
    if let Err(e) = i2c.write(ADS_ADDR, &[0x01, CFG_HIGH[ch], CFG_LOW]).await {
        log::error!("ADS1115 ch{} config write: {:?}", ch, e);
    }
    Timer::after(Duration::from_millis(9)).await; // 128 SPS → 7.8 ms
    if let Err(e) = i2c.write(ADS_ADDR, &[0x00]).await {
        log::error!("ADS1115 ch{} pointer write: {:?}", ch, e);
    }
    let mut buf = [0u8; 2];
    if let Err(e) = i2c.read(ADS_ADDR, &mut buf).await {
        log::error!("ADS1115 ch{} read: {:?}", ch, e);
    }
    i16::from_be_bytes(buf)
}

async fn ads_read_3ch<I: I2c>(i2c: &mut I, cfg: &config::Config) -> AnalogReading {
    AnalogReading {
        adc0: ads_read_channel(i2c, 0).await.saturating_add(cfg.offset_adc0),
        adc1: ads_read_channel(i2c, 1).await.saturating_add(cfg.offset_adc1),
        adc2: ads_read_channel(i2c, 2).await.saturating_add(cfg.offset_adc2),
    }
}

// ─── Embassy tasks ────────────────────────────────────────────────────────────

/// Runs the embassy-net network runner. Must never exit.
#[embassy_executor::task]
async fn net_task(mut runner: Runner<'static, Interface<'static>>) {
    runner.run().await;
}

/// Manages the WiFi STA connection and reconnects on drop.
#[embassy_executor::task]
async fn wifi_task(mut controller: WifiController<'static>) {
    loop {
        match controller.connect_async().await {
            Ok(info) => {
                log::info!("WiFi connected: {:?}", info);
                controller.wait_for_disconnect_async().await.ok();
                log::warn!("WiFi disconnected, reconnecting…");
            }
            Err(e) => log::error!("WiFi connect error: {:?}", e),
        }
        Timer::after(Duration::from_secs(5)).await;
    }
}

// ─── Entry point ─────────────────────────────────────────────────────────────

#[esp_rtos::main]
async fn main(spawner: Spawner) -> ! {
    esp_alloc::heap_allocator!(size: 80 * 1024);

    esp_println::logger::init_logger(log::LevelFilter::Info);

    let peripherals = esp_hal::init(esp_hal::Config::default());

    let timg0 = TimerGroup::new(peripherals.TIMG0);
    let sw_int = SoftwareInterruptControl::new(peripherals.SW_INTERRUPT);
    esp_rtos::start(timg0.timer0, sw_int.software_interrupt0);

    // ── Flash config ─────────────────────────────────────────────────────────
    let mut flash = FlashStorage::new(peripherals.FLASH);
    let mut cfg = config::load(&mut flash).unwrap_or_else(|| {
        panic!(
            "No config at 0x{:X}. Flash with: espflash erase-region 0x310000 0x1000 && \
             espflash write-bin 0x310000 config.bin",
            config::CONFIG_FLASH_OFFSET
        )
    });
    log::info!("Config loaded, device_id={}", cfg.device_id.as_str());

    // ── WiFi ─────────────────────────────────────────────────────────────────
    let sta_cfg = WifiConfig::Station(
        StationConfig::default()
            .with_ssid(cfg.wifi_ssid.as_str())
            .with_password(cfg.wifi_pass.as_str().into()),
    );
    let (wifi_ctrl, ifaces) = esp_radio::wifi::new(
        peripherals.WIFI,
        ControllerConfig::default().with_initial_config(sta_cfg),
    )
    .unwrap();

    // ── Network stack ─────────────────────────────────────────────────────────
    static RESOURCES: StaticCell<StackResources<4>> = StaticCell::new();
    let rng = Rng::new();
    let seed = (rng.random() as u64) << 32 | rng.random() as u64;

    let (stack, runner) = embassy_net::new(
        ifaces.station,
        embassy_net::Config::dhcpv4(Default::default()),
        RESOURCES.init(StackResources::new()),
        seed,
    );

    spawner.spawn(net_task(runner).unwrap());
    spawner.spawn(wifi_task(wifi_ctrl).unwrap());

    log::info!("Waiting for DHCP…");
    stack.wait_config_up().await;
    log::info!("IP: {:?}", stack.config_v4().map(|c| c.address));

    // ── Onboard LED — GPIO8, active-LOW (Super Mini v0) ─────────────────────
    let mut led = Output::new(peripherals.GPIO8.degrade(), Level::High, OutputConfig::default());

    // ── I2C for ADS1115 (GPIO21=SDA, GPIO20=SCL) ─────────────────────────────
    let mut i2c = HalI2c::new(peripherals.I2C0, I2cConfig::default())
        .expect("I2C init failed")
        .with_sda(peripherals.GPIO21)
        .with_scl(peripherals.GPIO20)
        .into_async();

    // ── MQTT application loop ─────────────────────────────────────────────────
    loop {
        run_mqtt_session(stack, &mut i2c, &mut led, &mut flash, &mut cfg).await;
        log::warn!("MQTT session ended, retrying in 5 s…");
        Timer::after(Duration::from_secs(5)).await;
    }
}

// ─── Core application logic ───────────────────────────────────────────────────

async fn run_mqtt_session(
    stack: Stack<'static>,
    i2c: &mut HalI2c<'_, esp_hal::Async>,
    led: &mut Output<'_>,
    flash: &mut FlashStorage<'_>,
    cfg: &mut config::Config,
) {
    let broker_ip = resolve_host(&stack, cfg.mqtt_host.as_str()).await;
    log::info!("Connecting to MQTT broker {}:{}", cfg.mqtt_host.as_str(), cfg.mqtt_port);

    let mut tcp_rx = [0u8; 1024];
    let mut tcp_tx = [0u8; 1024];
    let mut socket = TcpSocket::new(stack, &mut tcp_rx, &mut tcp_tx);

    // Timeout only for the initial connect handshake; cleared afterwards so
    // the socket does not expire between PINGREQ intervals.
    socket.set_timeout(Some(Duration::from_secs(15)));
    if let Err(e) = socket.connect((broker_ip, cfg.mqtt_port)).await {
        log::error!("TCP connect failed: {:?}", e);
        return;
    }
    socket.set_timeout(None);
    log::info!("TCP connected");

    let mut mqtt = MiniMqtt::new(socket);

    if mqtt
        .connect(cfg.device_id.as_str(), cfg.mqtt_user.as_str(), cfg.mqtt_pass.as_str())
        .await
        .is_err()
    {
        log::error!("MQTT CONNECT rejected by broker");
        return;
    }
    log::info!("MQTT connected as '{}'", cfg.device_id.as_str());

    let cmd_topic     = format!("{}/cmd",          cfg.device_id.as_str());
    let offset_topic  = format!("{}/offset/cmd",   cfg.device_id.as_str());
    let data_topic    = format!("{}/data",          cfg.device_id.as_str());
    let offset_state  = format!("{}/offset/state", cfg.device_id.as_str());
    let status_topic  = format!("{}/status",        cfg.device_id.as_str());

    if mqtt.subscribe(&cmd_topic).await.is_err() {
        log::error!("MQTT SUBSCRIBE failed for {}", cmd_topic);
        return;
    }
    if mqtt.subscribe(&offset_topic).await.is_err() {
        log::error!("MQTT SUBSCRIBE failed for {}", offset_topic);
        return;
    }
    log::info!("Subscribed to '{}' and '{}'", cmd_topic, offset_topic);

    if mqtt.publish(&status_topic, b"{\"status\":\"online\"}").await.is_err() {
        log::error!("MQTT hello publish failed");
        return;
    }
    log::info!("TX  topic='{}' payload={{\"status\":\"online\"}}", status_topic);

    let mut last_ping  = Instant::now();
    let mut last_alive = Instant::now();

    loop {
        // ── Receive with short timeout ────────────────────────────────────
        match with_timeout(Duration::from_millis(200), mqtt.read_packet()).await {
            Ok(Ok(Some(msg))) => {
                log::info!("RX  topic='{}' payload='{}'",
                    msg.topic.as_str(),
                    core::str::from_utf8(&msg.payload).unwrap_or("<binary>"));

                if msg.topic.as_str() == cmd_topic.as_str() {
                    match serde_json_core::from_slice::<CmdMessage>(&msg.payload) {
                        Ok((cmd, _)) if cmd.cmd.as_str() == "SendData" => {
                            blink(led).await;
                            let readings = ads_read_3ch(i2c, cfg).await;
                            let mut json = [0u8; 128];
                            if let Ok(n) = serde_json_core::ser::to_slice(&readings, &mut json) {
                                let json_str = core::str::from_utf8(&json[..n]).unwrap_or("?");
                                log::info!("TX  topic='{}' payload={}", data_topic, json_str);
                                if mqtt.publish(&data_topic, &json[..n]).await.is_err() {
                                    log::error!("MQTT data publish failed");
                                    return;
                                }
                                blink(led).await;
                            }
                        }
                        Ok((cmd, _)) if cmd.cmd.as_str() == "ReadOffsets" => {
                            let all = AllOffsets {
                                offset_adc0: cfg.offset_adc0,
                                offset_adc1: cfg.offset_adc1,
                                offset_adc2: cfg.offset_adc2,
                            };
                            let mut json = [0u8; 64];
                            if let Ok(n) = serde_json_core::ser::to_slice(&all, &mut json) {
                                let json_str = core::str::from_utf8(&json[..n]).unwrap_or("?");
                                log::info!("TX  topic='{}' payload={}", offset_state, json_str);
                                if mqtt.publish(&offset_state, &json[..n]).await.is_err() {
                                    log::error!("MQTT offset state publish failed");
                                    return;
                                }
                            }
                        }
                        Ok((cmd, _)) => log::warn!("Unknown cmd: {}", cmd.cmd.as_str()),
                        Err(e) => log::warn!("Bad cmd JSON: {:?}", e),
                    }
                } else if msg.topic.as_str() == offset_topic.as_str() {
                    match serde_json_core::from_slice::<OffsetCommand>(&msg.payload) {
                        Ok((cmd, _)) => {
                            let valid = match cmd.adc {
                                0 => { cfg.offset_adc0 = cmd.offset; true }
                                1 => { cfg.offset_adc1 = cmd.offset; true }
                                2 => { cfg.offset_adc2 = cmd.offset; true }
                                n => { log::warn!("Offset cmd: unknown adc {}", n); false }
                            };
                            if valid {
                                log::info!("Offset adc{} set to {}", cmd.adc, cmd.offset);
                                if config::save(flash, cfg).is_err() {
                                    log::error!("Failed to save config to flash");
                                }
                                let mut json = [0u8; 64];
                                if let Ok(n) = serde_json_core::ser::to_slice(&cmd, &mut json) {
                                    let json_str = core::str::from_utf8(&json[..n]).unwrap_or("?");
                                    log::info!("TX  topic='{}' payload={}", offset_state, json_str);
                                    if mqtt.publish(&offset_state, &json[..n]).await.is_err() {
                                        log::error!("MQTT offset state publish failed");
                                        return;
                                    }
                                }
                                blink(led).await;
                                Timer::after(Duration::from_millis(60)).await;
                                blink(led).await;
                            }
                        }
                        Err(e) => log::warn!("Bad offset JSON: {:?}", e),
                    }
                }
            }
            Ok(Err(_)) => {
                log::error!("MQTT connection lost");
                return;
            }
            _ => {} // timeout or non-PUBLISH packet
        }

        // ── Status alive every 60 s ──────────────────────────────────────
        if last_alive.elapsed() >= Duration::from_secs(60) {
            last_alive = Instant::now();
            log::info!("TX  topic='{}' payload={{\"status\":\"alive\"}}", status_topic);
            if mqtt.publish(&status_topic, b"{\"status\":\"alive\"}").await.is_err() {
                log::error!("MQTT alive publish failed");
                return;
            }
        }

        // ── Keepalive PINGREQ every 30 s ──────────────────────────────────
        if last_ping.elapsed() >= Duration::from_secs(30) {
            last_ping = Instant::now();
            log::debug!("MQTT ping");
            if mqtt.ping().await.is_err() {
                log::error!("MQTT ping failed");
                return;
            }
        }
    }
}

// ─── Helpers ─────────────────────────────────────────────────────────────────

/// Pulse the onboard LED once (active-LOW: LOW = on).
async fn blink(led: &mut Output<'_>) {
    led.set_low();
    Timer::after(Duration::from_millis(40)).await;
    led.set_high();
}

async fn resolve_host(stack: &Stack<'static>, host: &str) -> embassy_net::IpAddress {
    if let Ok(addr) = host.parse::<embassy_net::Ipv4Address>() {
        return embassy_net::IpAddress::Ipv4(addr);
    }
    loop {
        match stack.dns_query(host, DnsQueryType::A).await {
            Ok(addrs) if !addrs.is_empty() => return addrs[0],
            _ => {
                log::warn!("DNS lookup failed for {host}, retrying…");
                Timer::after(Duration::from_secs(5)).await;
            }
        }
    }
}
