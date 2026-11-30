//! Socket.IO v4 framing over a plain WebSocket, as much of it as the Brand Socket uses.
//!
//! Every WebSocket text frame is one packet; the Brand Socket never batches packets and sends no
//! binary frames. See AGENTS.md, section 10, of TradeLocker/brand-socket-api-docs.

use serde::Deserialize;
use serde_json::value::RawValue;
use std::time::Duration;

pub const NAMESPACE: &str = "/brand-socket";

/// Engine.IO defaults, used when the open packet leaves them out.
const DEFAULT_PING_INTERVAL_MILLIS: u64 = 25_000;
const DEFAULT_PING_TIMEOUT_MILLIS: u64 = 20_000;

#[derive(Debug, PartialEq)]
pub enum Packet {
    /// Engine.IO open (`0{...}`).
    Open(OpenPacket),
    /// Engine.IO close (`1`).
    Close,
    /// Engine.IO ping from the server (`2`), answered with [`pong`].
    Ping,
    /// Engine.IO pong (`3`).
    Pong,
    /// Socket.IO packet (`4...`) in our namespace.
    Message(SocketPacket),
    /// A Socket.IO packet for another namespace, or an Engine.IO packet type we do not use.
    Ignored,
}

#[derive(Debug, PartialEq)]
pub struct OpenPacket {
    pub ping_interval: Duration,
    pub ping_timeout: Duration,
}

impl OpenPacket {
    /// How long the socket may stay silent before it is considered dead.
    pub fn silence_timeout(&self) -> Duration {
        self.ping_interval + self.ping_timeout
    }
}

#[derive(Debug, PartialEq)]
pub enum SocketPacket {
    /// `40/brand-socket,{"sid":...}`: namespace joined.
    Connect,
    /// `41/brand-socket,`: namespace closed by the server.
    Disconnect,
    /// `42/brand-socket,["name",payload]`.
    Event { name: String, payload: String },
    /// `43/brand-socket,<id>[...]`: acknowledgement; we send no events with acknowledgement ids.
    Ack,
    /// `44/brand-socket,{...}`: namespace join refused.
    ConnectError(String),
}

#[derive(Debug, PartialEq)]
pub struct ParseError(pub String);

impl std::fmt::Display for ParseError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.0)
    }
}

#[derive(Deserialize)]
struct OpenPacketModel {
    #[serde(rename = "pingInterval")]
    ping_interval: Option<u64>,
    #[serde(rename = "pingTimeout")]
    ping_timeout: Option<u64>,
}

pub fn parse(frame: &str) -> Result<Packet, ParseError> {
    let mut chars = frame.chars();
    let Some(engine_type) = chars.next() else {
        return Err(ParseError("empty frame".to_string()));
    };
    let rest = chars.as_str();

    match engine_type {
        '0' => {
            let model: OpenPacketModel = serde_json::from_str(rest)
                .map_err(|err| ParseError(format!("open packet: {err}")))?;
            Ok(Packet::Open(OpenPacket {
                ping_interval: Duration::from_millis(
                    model.ping_interval.unwrap_or(DEFAULT_PING_INTERVAL_MILLIS),
                ),
                ping_timeout: Duration::from_millis(
                    model.ping_timeout.unwrap_or(DEFAULT_PING_TIMEOUT_MILLIS),
                ),
            }))
        }
        '1' => Ok(Packet::Close),
        '2' => Ok(Packet::Ping),
        '3' => Ok(Packet::Pong),
        '4' => parse_socket_packet(rest),
        _ => Ok(Packet::Ignored),
    }
}

fn parse_socket_packet(src: &str) -> Result<Packet, ParseError> {
    let mut chars = src.chars();
    let Some(socket_type) = chars.next() else {
        return Err(ParseError("socket packet without a type".to_string()));
    };
    let rest = chars.as_str();

    let (namespace, rest) = match rest.strip_prefix('/') {
        Some(_) => match rest.split_once(',') {
            Some((namespace, rest)) => (namespace, rest),
            None => (rest, ""),
        },
        None => ("/", rest),
    };

    if namespace != NAMESPACE {
        return Ok(Packet::Ignored);
    }

    // An acknowledgement id may sit between the namespace and the JSON body.
    let body = rest.trim_start_matches(|c: char| c.is_ascii_digit());

    let packet = match socket_type {
        '0' => SocketPacket::Connect,
        '1' => SocketPacket::Disconnect,
        '2' => {
            let (name, payload): (String, Box<RawValue>) = serde_json::from_str(body)
                .map_err(|err| ParseError(format!("event packet: {err}")))?;
            SocketPacket::Event {
                name,
                payload: payload.get().to_string(),
            }
        }
        '3' => SocketPacket::Ack,
        '4' => SocketPacket::ConnectError(body.to_string()),
        other => {
            return Err(ParseError(format!("unknown socket packet type {other:?}")));
        }
    };

    Ok(Packet::Message(packet))
}

/// Joins our namespace; sent after the Engine.IO open packet.
pub fn connect_namespace() -> String {
    format!("40{NAMESPACE},")
}

/// Leaves our namespace; sent before closing the WebSocket.
pub fn disconnect_namespace() -> String {
    format!("41{NAMESPACE},")
}

/// Answer to the server's ping.
pub fn pong() -> &'static str {
    "3"
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn open_packet_without_max_payload() {
        let packet = parse(r#"0{"sid":"abc","upgrades":[],"pingInterval":25000,"pingTimeout":20000}"#);

        assert_eq!(
            packet,
            Ok(Packet::Open(OpenPacket {
                ping_interval: Duration::from_secs(25),
                ping_timeout: Duration::from_secs(20),
            }))
        );
    }

    #[test]
    fn open_packet_with_extra_fields_and_defaults() {
        let Ok(Packet::Open(open)) = parse(r#"0{"sid":"abc","maxPayload":1000000}"#) else {
            panic!("expected an open packet");
        };

        assert_eq!(open.silence_timeout(), Duration::from_secs(45));
    }

    #[test]
    fn engine_ping_pong_close() {
        assert_eq!(parse("2"), Ok(Packet::Ping));
        assert_eq!(parse("3"), Ok(Packet::Pong));
        assert_eq!(parse("1"), Ok(Packet::Close));
    }

    #[test]
    fn namespace_connect_and_disconnect() {
        assert_eq!(
            parse(r#"40/brand-socket,{"sid":"abc"}"#),
            Ok(Packet::Message(SocketPacket::Connect))
        );
        assert_eq!(
            parse("41/brand-socket,"),
            Ok(Packet::Message(SocketPacket::Disconnect))
        );
    }

    #[test]
    fn stream_event_keeps_raw_payload() {
        let frame = r#"42/brand-socket,["stream",{"type":"Property","name":"SyncEnd"}]"#;

        assert_eq!(
            parse(frame),
            Ok(Packet::Message(SocketPacket::Event {
                name: "stream".to_string(),
                payload: r#"{"type":"Property","name":"SyncEnd"}"#.to_string(),
            }))
        );
    }

    #[test]
    fn connection_event() {
        let frame = r#"42/brand-socket,["connection",{"status":"ok","code":"connected","message":"Connected successfully."}]"#;

        let Ok(Packet::Message(SocketPacket::Event { name, payload })) = parse(frame) else {
            panic!("expected an event");
        };

        assert_eq!(name, "connection");
        assert!(payload.contains(r#""code":"connected""#));
    }

    #[test]
    fn ack_with_id() {
        assert_eq!(
            parse(r#"43/brand-socket,7[{"status":"ok"}]"#),
            Ok(Packet::Message(SocketPacket::Ack))
        );
    }

    #[test]
    fn other_namespace_is_ignored() {
        assert_eq!(parse(r#"40{"sid":"abc"}"#), Ok(Packet::Ignored));
        assert_eq!(parse(r#"42/other,["x",{}]"#), Ok(Packet::Ignored));
    }

    #[test]
    fn broken_frames_are_errors_not_panics() {
        assert!(parse("").is_err());
        assert!(parse("0{not json").is_err());
        assert!(parse("42/brand-socket,not json").is_err());
        assert!(parse("4").is_err());
    }

    #[test]
    fn outgoing_frames() {
        assert_eq!(connect_namespace(), "40/brand-socket,");
        assert_eq!(disconnect_namespace(), "41/brand-socket,");
        assert_eq!(pong(), "3");
    }
}
