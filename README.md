<p align="center">
  <img src="Logo_Goose.png" width="160" alt="Goose logo"/>
</p>

<h1 align="center">moon_temp_ads1115</h1>

<p align="center">
  Async Rust firmware for the ESP32-C3 Super Mini — three-channel NTC thermistor logger via ADS1115, published over MQTT with per-channel offset correction.
</p>

---

## Overview

`moon_temp_ads1115` is a no-std Embassy async firmware for the **ESP32-C3 Super Mini** that reads three NTC thermistors through an ADS1115 16-bit ADC and publishes the raw counts over MQTT once per minute.

- **3 analog inputs** (ADS1115 ch0–ch2) at ±4.096 V full-scale, 128 SPS single-shot
- **Per-channel offset correction** stored in flash, adjustable at runtime via MQTT without reflashing
- **WiFi + MQTT** credentials stored in a dedicated flash partition — no recompile to reprovision
- **Onboard LED** (GPIO8) blinks on every TX/RX

## Hardware

| Signal | Pin |
|---|---|
| ADS1115 SDA | GPIO21 |
| ADS1115 SCL | GPIO20 |
| ADS1115 ADDR | GND → I2C address 0x48 |
| Onboard LED | GPIO8 (active-LOW) |

ADS1115 configured for single-shot mode, PGA ±4.096 V, 128 SPS (≈ 7.8 ms/conversion).

## MQTT Topics

`{id}` = `device_id` from flash config.

| Direction | Topic | Payload |
|---|---|---|
| Subscribe | `{id}/cmd` | `{"cmd":"SendData"}` |
| Subscribe | `{id}/offset/cmd` | `{"adc":0,"offset":-50}` |
| Publish | `{id}/data` | `{"adc0":12832,"adc1":12737,"adc2":12825}` |
| Publish | `{id}/offset/state` | `{"adc":0,"offset":-50}` *(echoed on set)* |
| Publish | `{id}/status` | `{"status":"online"}` / `{"status":"alive"}` |

### Offset correction

The offset value is added to the raw ADS1115 reading before publishing and saved to flash immediately — it persists across reboots. To align channel 1 up by 95 counts:

```bash
mosquitto_pub -h 192.168.1.100 -t moon-temp-001/offset/cmd -m '{"adc":1,"offset":95}'
```

The device echoes the new offset back on `{id}/offset/state` as confirmation.

## Toolchain

Requires nightly Rust and the RISC-V target (already configured via `rust-toolchain.toml`):

```bash
rustup toolchain install nightly
rustup target add riscv32imc-unknown-none-elf
cargo install espflash
```

## Provisioning

Edit credentials in `tools/provision.py` then flash:

```bash
python3 tools/provision.py --flash
```

Config is stored in a dedicated 4 KB flash partition at `0x310000`. Fields:

```python
CONFIG = {
    "wifi_ssid":    "YourSSID",
    "wifi_pass":    "YourPassword",
    "mqtt_host":    "192.168.1.100",
    "mqtt_port":    1883,
    "mqtt_user":    "",
    "mqtt_pass":    "",
    "device_id":    "moon-temp-001",
    "offset_adc0":  0,
    "offset_adc1":  0,
    "offset_adc2":  0,
}
```

## Build & Flash

```bash
cargo run --release
```

`espflash` flashes and opens the serial monitor automatically. To monitor an already-flashed device:

```bash
espflash monitor
```

## Stack

| Crate | Role |
|---|---|
| `esp-hal 1.1` | Hardware abstraction (I2C, RNG) |
| `esp-rtos 0.3` | Embassy async scheduler + time driver |
| `esp-radio 0.18` | WiFi driver |
| `embassy-net 0.9` | TCP/IP + DNS |
| `esp-storage 0.9` | Flash config partition |
| `mqtt_mini` | Minimal MQTT 3.1.1 (built-in, no external dep) |

## License

MIT
