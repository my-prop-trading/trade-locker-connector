//! Brand Socket client against a local fake server speaking the Socket.IO v4 frames of
//! TradeLocker's Brand Socket (AGENTS.md, section 10, of TradeLocker/brand-socket-api-docs).

use futures_util::{SinkExt, StreamExt};
use std::collections::HashMap;
use std::sync::{Arc, Mutex};
use std::time::Duration;
use tokio::net::{TcpListener, TcpStream};
use tokio::sync::mpsc;
use tokio_tungstenite::tungstenite::handshake::server::{Request, Response};
use tokio_tungstenite::tungstenite::Message;
use tokio_tungstenite::WebSocketStream;
use trade_locker_connector::brand_socket::api_client::{BrandSocketApiClient, BrandSocketApiConfig};
use trade_locker_connector::brand_socket::callback::BrandSocketApiEventHandler;
use trade_locker_connector::brand_socket::connection_policy::{
    BrandSocketStopReason, ConnectionStatus,
};
use trade_locker_connector::brand_socket::models::BrandSocketEvent;
use trade_locker_connector::brand_socket::session_end::{SessionEndInfo, SessionEndReason};
use trade_locker_connector::models::AccountType;

const WAIT: Duration = Duration::from_secs(5);

/// The HTTP upgrade request as the server saw it.
#[derive(Debug, Clone)]
struct Upgrade {
    uri: String,
    api_key: Option<String>,
    user_agent: Option<String>,
}

struct FakeServer {
    url: String,
    connections: mpsc::UnboundedReceiver<(Upgrade, WebSocketStream<TcpStream>)>,
}

impl FakeServer {
    async fn start() -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("http://{}", listener.local_addr().unwrap());
        let (sender, connections) = mpsc::unbounded_channel();

        tokio::spawn(async move {
            while let Ok((tcp, _)) = listener.accept().await {
                let upgrade = Arc::new(Mutex::new(None));
                let seen = upgrade.clone();
                let callback = move |request: &Request, response: Response| {
                    let header = |name: &str| {
                        request
                            .headers()
                            .get(name)
                            .and_then(|value| value.to_str().ok())
                            .map(str::to_string)
                    };
                    seen.lock().unwrap().replace(Upgrade {
                        uri: request.uri().to_string(),
                        api_key: header("brand-api-key"),
                        user_agent: header("user-agent"),
                    });
                    Ok(response)
                };

                if let Ok(ws) = tokio_tungstenite::accept_hdr_async(tcp, callback).await {
                    let upgrade = upgrade.lock().unwrap().take().unwrap();
                    let _ = sender.send((upgrade, ws));
                }
            }
        });

        Self { url, connections }
    }

    async fn next_connection(&mut self) -> (Upgrade, Session) {
        let (upgrade, ws) = tokio::time::timeout(WAIT, self.connections.recv())
            .await
            .expect("client did not connect")
            .unwrap();
        (upgrade, Session { ws })
    }

    async fn expect_no_connection(&mut self, within: Duration) {
        let result = tokio::time::timeout(within, self.connections.recv()).await;
        assert!(result.is_err(), "client connected again");
    }
}

struct Session {
    ws: WebSocketStream<TcpStream>,
}

impl Session {
    async fn send(&mut self, frame: &str) {
        self.ws.send(Message::text(frame)).await.unwrap();
    }

    async fn recv_text(&mut self) -> String {
        loop {
            let message = tokio::time::timeout(WAIT, self.ws.next())
                .await
                .expect("no frame from client")
                .expect("stream ended")
                .unwrap();
            if let Message::Text(text) = message {
                return text.as_str().to_string();
            }
        }
    }

    /// Engine.IO open without `maxPayload`, as the new Brand Socket sends it, then the namespace
    /// join and `connected`.
    async fn accept(&mut self, ping_interval_millis: u64, ping_timeout_millis: u64) {
        self.send(&format!(
            r#"0{{"sid":"sid-1","upgrades":[],"pingInterval":{ping_interval_millis},"pingTimeout":{ping_timeout_millis}}}"#
        ))
        .await;
        assert_eq!(self.recv_text().await, "40/brand-socket,");
        self.send(r#"40/brand-socket,{"sid":"sid-2"}"#).await;
        self.send(&status_frame("ok", "connected")).await;
    }

    async fn stream(&mut self, payload: &str) {
        self.send(&format!(r#"42/brand-socket,["stream",{payload}]"#))
            .await;
    }
}

fn status_frame(status: &str, code: &str) -> String {
    format!(
        r#"42/brand-socket,["connection",{{"status":"{status}","code":"{code}","message":"test"}}]"#
    )
}

const ACCOUNT_STATUS: &str = r#"{"type":"AccountStatus","accountId":"L#1","userGroupId":"1","currency":"USD","balance":"100","positionPnLs":[]}"#;
const SYNC_END: &str = r#"{"type":"Property","name":"SyncEnd"}"#;

struct Config {
    url: String,
    sync_timeout: Duration,
}

#[async_trait::async_trait]
impl BrandSocketApiConfig for Config {
    async fn get_server_url(&self) -> String {
        self.url.clone()
    }
    async fn get_api_key(&self) -> String {
        "test-key".to_string()
    }
    async fn get_account_type(&self) -> AccountType {
        AccountType::Live
    }
    async fn get_user_agent(&self) -> String {
        "fake-server-test".to_string()
    }
    async fn get_sync_timeout(&self) -> Duration {
        self.sync_timeout
    }
}

#[derive(Default)]
struct Recorder {
    log: Mutex<Vec<String>>,
    sync_ends: Mutex<Vec<Duration>>,
    session_ends: Mutex<Vec<SessionEndInfo>>,
}

impl Recorder {
    fn log(&self) -> Vec<String> {
        self.log.lock().unwrap().clone()
    }

    fn sync_ends(&self) -> usize {
        self.sync_ends.lock().unwrap().len()
    }

    /// Waits for the n-th (1-based) ended session; the handler runs on its own task.
    async fn session_end(&self, n: usize) -> SessionEndInfo {
        tokio::time::timeout(WAIT, async {
            loop {
                if let Some(end) = self.session_ends.lock().unwrap().get(n - 1) {
                    return end.clone();
                }
                tokio::time::sleep(Duration::from_millis(20)).await;
            }
        })
        .await
        .expect("session did not end")
    }
}

#[async_trait::async_trait]
impl BrandSocketApiEventHandler for Recorder {
    async fn on_event(&self, event: BrandSocketEvent, _payload: &str) {
        self.log
            .lock()
            .unwrap()
            .push(event.get_message_type().to_string());
    }
    async fn on_connected(&self) {
        self.log.lock().unwrap().push("connected".to_string());
    }
    async fn on_disconnected(&self) {
        self.log.lock().unwrap().push("disconnected".to_string());
    }
    async fn on_connection_status(&self, status: &ConnectionStatus) {
        self.log
            .lock()
            .unwrap()
            .push(format!("status:{}", status.code));
    }
    async fn on_sync_ended(&self, after_accepted: Duration) {
        self.sync_ends.lock().unwrap().push(after_accepted);
    }
    async fn on_session_ended(&self, end: &SessionEndInfo) {
        self.session_ends.lock().unwrap().push(end.clone());
    }
}

struct Silent;

impl rust_extensions::Logger for Silent {
    fn write_info(&self, _: String, _: String, _: Option<HashMap<String, String>>) {}
    fn write_warning(&self, _: String, _: String, _: Option<HashMap<String, String>>) {}
    fn write_error(&self, _: String, _: String, _: Option<HashMap<String, String>>) {}
    fn write_fatal_error(&self, _: String, _: String, _: Option<HashMap<String, String>>) {}
    fn write_debug_info(&self, _: String, _: String, _: Option<HashMap<String, String>>) {}
}

fn client(server: &FakeServer) -> (BrandSocketApiClient, Arc<Recorder>) {
    client_with_sync_timeout(server, Duration::from_secs(120))
}

fn client_with_sync_timeout(
    server: &FakeServer,
    sync_timeout: Duration,
) -> (BrandSocketApiClient, Arc<Recorder>) {
    let recorder = Arc::new(Recorder::default());
    let client = BrandSocketApiClient::new(
        recorder.clone(),
        Arc::new(Config {
            url: server.url.clone(),
            sync_timeout,
        }),
        Arc::new(Silent),
    );
    (client, recorder)
}

#[tokio::test]
async fn snapshot_up_to_sync_end() {
    let mut server = FakeServer::start().await;
    let (client, recorder) = client(&server);
    client.connect().await.unwrap();

    let (upgrade, mut session) = server.next_connection().await;
    assert!(upgrade
        .uri
        .ends_with("/brand-api/socket.io/?EIO=4&transport=websocket&type=LIVE"));
    assert_eq!(upgrade.api_key.as_deref(), Some("test-key"));
    assert_eq!(upgrade.user_agent.as_deref(), Some("fake-server-test"));

    session.accept(25_000, 20_000).await;
    session.stream(ACCOUNT_STATUS).await;
    session.stream(r#"{"type":"SomethingNew","field":"x"}"#).await;
    session.stream(SYNC_END).await;

    client.wait_until_sync_ended(WAIT).await.unwrap();
    assert!(client.is_connected().await);
    assert!(client.get_last_event_timestamp().is_some());
    assert_eq!(
        recorder.log(),
        vec!["connected", "status:connected", "AccountStatus", "Property"]
    );

    // Engine.IO ping is answered with pong.
    session.send("2").await;
    assert_eq!(session.recv_text().await, "3");

    client.disconnect().await.unwrap();
    assert_eq!(session.recv_text().await, "41/brand-socket,");
    assert_eq!(client.get_stop_reason(), Some(BrandSocketStopReason::Requested));
    assert!(!client.is_connected().await);

    assert_eq!(recorder.sync_ends(), 1);
    let end = recorder.session_end(1).await;
    assert_eq!(end.reason, SessionEndReason::StopRequested);
    assert!(end.synced);
    assert!(end.accepted_for.is_some());
    assert_eq!(end.last_status_code.as_deref(), Some("connected"));
}

#[tokio::test]
async fn shutdown_reconnects_with_a_new_snapshot() {
    let mut server = FakeServer::start().await;
    let (client, recorder) = client(&server);
    client.connect().await.unwrap();

    let (_, mut first) = server.next_connection().await;
    first.accept(25_000, 20_000).await;
    first.stream(SYNC_END).await;
    client.wait_until_sync_ended(WAIT).await.unwrap();

    first.send(&status_frame("ok", "shutdown")).await;
    first.send("41/brand-socket,").await;
    drop(first);

    // Reconnects after 1-5 s; the sync flag belongs to the new connection.
    let (_, mut second) = tokio::time::timeout(Duration::from_secs(7), server.next_connection())
        .await
        .unwrap();
    assert!(client.wait_until_sync_ended(Duration::from_millis(300)).await.is_err());

    second.accept(25_000, 20_000).await;
    second.stream(SYNC_END).await;
    client.wait_until_sync_ended(WAIT).await.unwrap();
    assert_eq!(client.get_stop_reason(), None);

    let log = recorder.log();
    assert_eq!(log.iter().filter(|entry| *entry == "connected").count(), 2);
    assert!(log.contains(&"disconnected".to_string()));

    // A TradeLocker deploy: told apart from other closes by the last status.
    let end = recorder.session_end(1).await;
    assert_eq!(end.reason, SessionEndReason::NamespaceClosed);
    assert!(end.synced);
    assert_eq!(end.last_status_code.as_deref(), Some("shutdown"));
    assert_eq!(recorder.sync_ends(), 2);

    client.disconnect().await.unwrap();
}

#[tokio::test]
async fn replaced_connection_stops_for_good() {
    let mut server = FakeServer::start().await;
    let (client, _) = client(&server);
    client.connect().await.unwrap();

    let (_, mut session) = server.next_connection().await;
    session.accept(25_000, 20_000).await;
    session.stream(SYNC_END).await;
    client.wait_until_sync_ended(WAIT).await.unwrap();

    session.send(&status_frame("ok", "disconnected")).await;
    session.send("41/brand-socket,").await;

    server.expect_no_connection(Duration::from_secs(3)).await;
    assert!(matches!(
        client.get_stop_reason(),
        Some(BrandSocketStopReason::Replaced(status)) if status.code == "disconnected"
    ));
    assert!(!client.is_connected().await);
    assert!(client.wait_until_sync_ended(WAIT).await.is_err());
}

#[tokio::test]
async fn handshake_error_is_not_retried() {
    let mut server = FakeServer::start().await;
    let (client, _) = client(&server);
    client.connect().await.unwrap();

    let (_, mut session) = server.next_connection().await;
    session
        .send(r#"0{"sid":"sid-1","upgrades":[],"pingInterval":25000,"pingTimeout":20000}"#)
        .await;
    assert_eq!(session.recv_text().await, "40/brand-socket,");
    session.send(r#"40/brand-socket,{"sid":"sid-2"}"#).await;
    session.send(&status_frame("error", "badRequest")).await;
    session.send("41/brand-socket,").await;

    server.expect_no_connection(Duration::from_secs(3)).await;
    assert!(matches!(
        client.get_stop_reason(),
        Some(BrandSocketStopReason::Rejected(status)) if status.code == "badRequest"
    ));
}

#[tokio::test]
async fn silent_socket_is_dropped_and_reconnected() {
    let mut server = FakeServer::start().await;
    let (client, recorder) = client(&server);
    client.connect().await.unwrap();

    // Silence budget = pingInterval + pingTimeout = 300 ms.
    let (_, mut first) = server.next_connection().await;
    first.accept(200, 100).await;
    first.stream(SYNC_END).await;
    client.wait_until_sync_ended(WAIT).await.unwrap();

    let (_, _second) = server.next_connection().await;
    assert_eq!(client.get_stop_reason(), None);

    let end = recorder.session_end(1).await;
    assert_eq!(end.reason, SessionEndReason::Silence);
    assert!(end.synced);

    client.disconnect().await.unwrap();
    drop(first);
}

#[tokio::test]
async fn missing_sync_end_reconnects() {
    let mut server = FakeServer::start().await;
    let (client, recorder) = client_with_sync_timeout(&server, Duration::from_millis(500));
    client.connect().await.unwrap();

    let (_, mut first) = server.next_connection().await;
    first.accept(25_000, 20_000).await;

    // A snapshot that never ends: statuses keep coming, SyncEnd does not.
    let feeder = tokio::spawn(async move {
        for _ in 0..30 {
            first.stream(ACCOUNT_STATUS).await;
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
        first
    });

    let (_, mut second) = server.next_connection().await;
    assert_eq!(client.get_stop_reason(), None);

    let end = recorder.session_end(1).await;
    assert_eq!(end.reason, SessionEndReason::SyncTimeout);
    assert!(!end.synced);
    assert!(end.accepted_for.is_some());
    assert_eq!(recorder.sync_ends(), 0);

    second.accept(25_000, 20_000).await;
    second.stream(SYNC_END).await;
    client.wait_until_sync_ended(WAIT).await.unwrap();

    client.disconnect().await.unwrap();
    feeder.abort();
}

#[tokio::test]
async fn unreachable_server_reports_a_failed_attempt() {
    // A port nothing listens on.
    let url = {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        format!("http://{}", listener.local_addr().unwrap())
    };
    let recorder = Arc::new(Recorder::default());
    let client = BrandSocketApiClient::new(
        recorder.clone(),
        Arc::new(Config {
            url,
            sync_timeout: Duration::from_secs(120),
        }),
        Arc::new(Silent),
    );
    client.connect().await.unwrap();

    let end = recorder.session_end(1).await;
    assert_eq!(end.reason, SessionEndReason::ConnectFailed);
    assert!(!end.synced);
    assert_eq!(end.accepted_for, None);
    assert_eq!(end.last_status_code, None);
    // Never accepted, so no `on_disconnected`.
    assert!(recorder.log().is_empty());

    client.disconnect().await.unwrap();
}

#[tokio::test]
async fn server_silent_before_connected_is_a_handshake_timeout() {
    let mut server = FakeServer::start().await;
    let (client, recorder) = client(&server);
    client.connect().await.unwrap();

    // Engine.IO open with a 300 ms silence budget, then nothing: no namespace join, no `connected`.
    let (_, mut session) = server.next_connection().await;
    session
        .send(r#"0{"sid":"sid-1","upgrades":[],"pingInterval":200,"pingTimeout":100}"#)
        .await;

    let end = recorder.session_end(1).await;
    assert_eq!(end.reason, SessionEndReason::HandshakeTimeout);
    assert_eq!(end.accepted_for, None);
    assert!(recorder.log().is_empty());

    client.disconnect().await.unwrap();
}

#[test]
fn every_reason_has_its_own_label() {
    let labels: std::collections::HashSet<_> =
        SessionEndReason::ALL.iter().map(|reason| reason.as_str()).collect();
    assert_eq!(labels.len(), SessionEndReason::ALL.len());
}
