use heapless::String;
use serde::{Deserialize, Serialize};

/// Incoming MQTT command requesting a data snapshot.
/// Topic: `{device_id}/cmd`
/// Example: `{"cmd":"SendData"}`
#[derive(Deserialize, Debug)]
pub struct CmdMessage {
    pub cmd: String<32>,
}

/// Incoming MQTT command to adjust per-channel ADC offset.
/// Topic: `{device_id}/offset/cmd`
/// Example: `{"adc":0,"offset":-50}`
#[derive(Deserialize, Serialize, Debug)]
pub struct OffsetCommand {
    /// ADC channel index (0–2)
    pub adc: u8,
    /// Offset added to raw ADC value before publishing
    pub offset: i16,
}

/// Outgoing MQTT raw ADC readings from ADS1115 channels 0–2 (offset applied).
/// Topic: `{device_id}/data`
/// Example: `{"adc0":1234,"adc1":5678,"adc2":9012}`
#[derive(Serialize, Debug)]
pub struct AnalogReading {
    pub adc0: i16,
    pub adc1: i16,
    pub adc2: i16,
}

/// Outgoing MQTT response to a `ReadOffsets` command.
/// Topic: `{device_id}/offset/state`
/// Example: `{"offset_adc0":0,"offset_adc1":-50,"offset_adc2":12}`
#[derive(Serialize, Debug)]
pub struct AllOffsets {
    pub offset_adc0: i16,
    pub offset_adc1: i16,
    pub offset_adc2: i16,
}
