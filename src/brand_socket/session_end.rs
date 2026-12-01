//! How a Brand Socket connection attempt or session ended, for the handler's metrics.

use std::time::Duration;

/// What closed a connection attempt or session. The free-form cause goes to the log; this is the
/// bounded set a metric can be labelled with.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SessionEndReason {
    /// The server address, TCP, TLS or the HTTP upgrade failed.
    ConnectFailed,
    /// No `connection` status with code `connected` within the handshake timeout.
    HandshakeTimeout,
    /// The server accepted the connection, `SyncEnd` did not arrive within the sync timeout.
    SyncTimeout,
    /// No frame within the Engine.IO ping budget.
    Silence,
    /// The WebSocket stream ended without a close frame.
    StreamEnded,
    WebSocketError,
    /// The server sent a WebSocket close frame.
    WebSocketClosed,
    /// The server sent an Engine.IO close packet.
    EngineIoClosed,
    /// The server closed the `/brand-socket` namespace.
    NamespaceClosed,
    /// The server refused to join the namespace.
    NamespaceRefused,
    /// Joining the namespace or answering a ping failed on our side.
    SendFailed,
    /// [`super::api_client::BrandSocketApiClient::disconnect`] was called.
    StopRequested,
    /// A close path that did not set its reason: a bug in the connector, never expected.
    Unknown,
}

impl SessionEndReason {
    /// Every reason, e.g. to create zero-valued metric series up front.
    pub const ALL: [SessionEndReason; 13] = [
        SessionEndReason::ConnectFailed,
        SessionEndReason::HandshakeTimeout,
        SessionEndReason::SyncTimeout,
        SessionEndReason::Silence,
        SessionEndReason::StreamEnded,
        SessionEndReason::WebSocketError,
        SessionEndReason::WebSocketClosed,
        SessionEndReason::EngineIoClosed,
        SessionEndReason::NamespaceClosed,
        SessionEndReason::NamespaceRefused,
        SessionEndReason::SendFailed,
        SessionEndReason::StopRequested,
        SessionEndReason::Unknown,
    ];

    /// Stable name for logs and metric labels.
    pub fn as_str(&self) -> &'static str {
        match self {
            SessionEndReason::ConnectFailed => "connect_failed",
            SessionEndReason::HandshakeTimeout => "handshake_timeout",
            SessionEndReason::SyncTimeout => "sync_timeout",
            SessionEndReason::Silence => "silence",
            SessionEndReason::StreamEnded => "stream_ended",
            SessionEndReason::WebSocketError => "websocket_error",
            SessionEndReason::WebSocketClosed => "websocket_closed",
            SessionEndReason::EngineIoClosed => "engine_io_closed",
            SessionEndReason::NamespaceClosed => "namespace_closed",
            SessionEndReason::NamespaceRefused => "namespace_refused",
            SessionEndReason::SendFailed => "send_failed",
            SessionEndReason::StopRequested => "stop_requested",
            SessionEndReason::Unknown => "unknown",
        }
    }
}

/// One ended connection attempt or session, reported to the handler whatever the cause.
#[derive(Debug, Clone, PartialEq)]
pub struct SessionEndInfo {
    pub reason: SessionEndReason,
    /// `SyncEnd` arrived before the close.
    pub synced: bool,
    /// From the accepted `connected` status to the close; None if the server never accepted it.
    pub accepted_for: Option<Duration>,
    /// `code` of the last `connection` status, e.g. `shutdown` for a TradeLocker deploy.
    pub last_status_code: Option<String>,
}
