//! Minimal MQTT 3.1.1 client — QoS 0 only, no_std + alloc.
//!
//! Supports: CONNECT, SUBSCRIBE, PUBLISH (QoS 0), PINGREQ/PINGRESP.
//! All incoming non-PUBLISH packets are silently consumed.

use embedded_io_async::{Read, Write};

pub const MAX_TOPIC: usize = 128;
pub const MAX_PAYLOAD: usize = 512;

/// Data from an incoming PUBLISH packet.
pub struct Incoming {
    pub topic:   heapless::String<MAX_TOPIC>,
    pub payload: heapless::Vec<u8, MAX_PAYLOAD>,
}

/// Minimal MQTT 3.1.1 client wrapping any Read+Write socket.
pub struct MiniMqtt<S> {
    socket: S,
    buf: [u8; 640],
}

impl<S: Read + Write> MiniMqtt<S> {
    pub fn new(socket: S) -> Self {
        Self { socket, buf: [0u8; 640] }
    }

    /// Send CONNECT and wait for CONNACK. Returns Err on rejection or I/O failure.
    pub async fn connect(
        &mut self,
        client_id: &str,
        user: &str,
        pass: &str,
    ) -> Result<(), ()> {
        let n = build_connect(&mut self.buf, client_id, user, pass, 60);
        write_all(&mut self.socket, &self.buf[..n]).await?;

        // CONNACK is exactly 4 bytes: 0x20 0x02 <ack_flags> <return_code>
        let mut ack = [0u8; 4];
        read_exact(&mut self.socket, &mut ack).await?;
        if ack[0] != 0x20 || ack[1] != 0x02 {
            return Err(());
        }
        if ack[3] != 0x00 {
            return Err(());
        }
        Ok(())
    }

    /// Send SUBSCRIBE and wait for SUBACK.
    pub async fn subscribe(&mut self, topic: &str) -> Result<(), ()> {
        let n = build_subscribe(&mut self.buf, topic, 1);
        write_all(&mut self.socket, &self.buf[..n]).await?;

        // Consume SUBACK (variable length; at minimum 5 bytes for a single topic)
        let mut hdr = [0u8; 1];
        read_exact(&mut self.socket, &mut hdr).await?;
        if hdr[0] != 0x90 {
            return Err(());
        }
        let (remaining, _) = read_varlen(&mut self.socket).await?;
        // Consume remaining bytes of SUBACK
        let mut discard = [0u8; 1];
        for _ in 0..remaining {
            read_exact(&mut self.socket, &mut discard).await?;
        }
        Ok(())
    }

    /// Publish a message at QoS 0 (fire-and-forget).
    pub async fn publish(&mut self, topic: &str, payload: &[u8]) -> Result<(), ()> {
        let n = build_publish(&mut self.buf, topic, payload)?;
        write_all(&mut self.socket, &self.buf[..n]).await
    }

    /// Send a PINGREQ. Call periodically to keep the connection alive.
    pub async fn ping(&mut self) -> Result<(), ()> {
        write_all(&mut self.socket, &[0xC0, 0x00]).await
    }

    /// Read one incoming packet. Returns `Some(Incoming)` for PUBLISH packets,
    /// `None` for any other valid packet (PINGRESP, etc.), or `Err` on failure.
    pub async fn read_packet(&mut self) -> Result<Option<Incoming>, ()> {
        let mut first = [0u8; 1];
        read_exact(&mut self.socket, &mut first).await?;

        let (remaining, _) = read_varlen(&mut self.socket).await?;

        match first[0] >> 4 {
            3 => {
                // PUBLISH — parse topic + payload
                if remaining > MAX_TOPIC + MAX_PAYLOAD + 4 {
                    return Err(());
                }
                let buf = &mut self.buf[..remaining];
                read_exact(&mut self.socket, buf).await?;
                Ok(Some(parse_publish(buf)?))
            }
            _ => {
                // Consume and discard any non-PUBLISH packet
                let mut discard = [0u8; 1];
                for _ in 0..remaining {
                    read_exact(&mut self.socket, &mut discard).await?;
                }
                Ok(None)
            }
        }
    }
}

// ─── Packet builders ─────────────────────────────────────────────────────────

fn build_connect(buf: &mut [u8], client_id: &str, user: &str, pass: &str, keepalive: u16) -> usize {
    let cid_len = client_id.len();
    let user_len = user.len();
    let pass_len = pass.len();

    let mut flags = 0x02u8; // clean session
    if !user.is_empty() { flags |= 0x80; }
    if !pass.is_empty() { flags |= 0x40; }

    // Variable header: protocol name + level + flags + keepalive = 10 bytes
    let payload_len = 2 + cid_len
        + if !user.is_empty() { 2 + user_len } else { 0 }
        + if !pass.is_empty() { 2 + pass_len } else { 0 };
    let remaining = 10 + payload_len;

    let mut i = 0;
    buf[i] = 0x10; i += 1;
    i += encode_varlen(remaining, &mut buf[i..]);

    // Protocol name "MQTT"
    buf[i..i+2].copy_from_slice(&[0x00, 0x04]); i += 2;
    buf[i..i+4].copy_from_slice(b"MQTT"); i += 4;
    buf[i] = 0x04; i += 1; // protocol level
    buf[i] = flags; i += 1;
    buf[i..i+2].copy_from_slice(&keepalive.to_be_bytes()); i += 2;

    i = write_mqtt_str(buf, i, client_id);
    if !user.is_empty() { i = write_mqtt_str(buf, i, user); }
    if !pass.is_empty() { i = write_mqtt_str(buf, i, pass); }
    i
}

fn build_subscribe(buf: &mut [u8], topic: &str, packet_id: u16) -> usize {
    let tlen = topic.len();
    let remaining = 2 + 2 + tlen + 1; // pkt_id + topic_len + topic + qos

    let mut i = 0;
    buf[i] = 0x82; i += 1;
    i += encode_varlen(remaining, &mut buf[i..]);
    buf[i..i+2].copy_from_slice(&packet_id.to_be_bytes()); i += 2;
    i = write_mqtt_str(buf, i, topic);
    buf[i] = 0x00; i += 1; // QoS 0
    i
}

fn build_publish(buf: &mut [u8], topic: &str, payload: &[u8]) -> Result<usize, ()> {
    let tlen = topic.len();
    let remaining = 2 + tlen + payload.len();
    if remaining + 5 > buf.len() { return Err(()); }

    let mut i = 0;
    buf[i] = 0x30; i += 1; // PUBLISH QoS 0
    i += encode_varlen(remaining, &mut buf[i..]);
    i = write_mqtt_str(buf, i, topic);
    buf[i..i+payload.len()].copy_from_slice(payload);
    i += payload.len();
    Ok(i)
}

fn parse_publish(buf: &[u8]) -> Result<Incoming, ()> {
    if buf.len() < 2 { return Err(()); }
    let topic_len = u16::from_be_bytes([buf[0], buf[1]]) as usize;
    if buf.len() < 2 + topic_len { return Err(()); }

    let topic_bytes = &buf[2..2 + topic_len];
    let topic_str = core::str::from_utf8(topic_bytes).map_err(|_| ())?;
    let payload_bytes = &buf[2 + topic_len..];

    let mut topic: heapless::String<MAX_TOPIC> = heapless::String::new();
    topic.push_str(topic_str).map_err(|_| ())?;

    let mut payload: heapless::Vec<u8, MAX_PAYLOAD> = heapless::Vec::new();
    payload.extend_from_slice(payload_bytes).map_err(|_| ())?;

    Ok(Incoming { topic, payload })
}

// ─── Encoding helpers ─────────────────────────────────────────────────────────

fn encode_varlen(mut n: usize, buf: &mut [u8]) -> usize {
    let mut i = 0;
    loop {
        let mut byte = (n % 128) as u8;
        n /= 128;
        if n > 0 { byte |= 0x80; }
        buf[i] = byte;
        i += 1;
        if n == 0 { break; }
    }
    i
}

fn write_mqtt_str(buf: &mut [u8], pos: usize, s: &str) -> usize {
    let mut i = pos;
    let len = s.len();
    buf[i..i+2].copy_from_slice(&(len as u16).to_be_bytes()); i += 2;
    buf[i..i+len].copy_from_slice(s.as_bytes()); i += len;
    i
}

// ─── I/O helpers ─────────────────────────────────────────────────────────────

async fn read_exact<R: Read>(r: &mut R, buf: &mut [u8]) -> Result<(), ()> {
    let mut pos = 0;
    while pos < buf.len() {
        match r.read(&mut buf[pos..]).await {
            Ok(0) => return Err(()),
            Ok(n) => pos += n,
            Err(_) => return Err(()),
        }
    }
    Ok(())
}

async fn write_all<W: Write>(w: &mut W, buf: &[u8]) -> Result<(), ()> {
    let mut pos = 0;
    while pos < buf.len() {
        match w.write(&buf[pos..]).await {
            Ok(0) => return Err(()),
            Ok(n) => pos += n,
            Err(_) => return Err(()),
        }
    }
    Ok(())
}

async fn read_varlen<R: Read>(r: &mut R) -> Result<(usize, usize), ()> {
    let mut result = 0usize;
    let mut shift = 0;
    let mut hdr_bytes = 0;
    loop {
        let mut byte = [0u8; 1];
        read_exact(r, &mut byte).await?;
        hdr_bytes += 1;
        result |= ((byte[0] & 0x7F) as usize) << shift;
        if byte[0] & 0x80 == 0 { break; }
        shift += 7;
        if shift >= 28 { return Err(()); }
    }
    Ok((result, hdr_bytes))
}
