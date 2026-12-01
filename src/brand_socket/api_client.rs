use super::callback::{BrandSocketApiEventHandler, BrandSocketApiInner, Dispatch};
use super::connection_policy::{
    after_close, jitter, AfterClose, BrandSocketStopReason, ConnectionStatus, ReconnectSchedule,
};
use super::models::BrandSocketEventDeserialized;
use super::session_end::{SessionEndInfo, SessionEndReason};
use super::socket_io::{self, Packet, SocketPacket};
use super::transport::{self, BrandSocketStream};
use crate::models::AccountType;
use futures_util::{SinkExt, StreamExt};
use rust_extensions::date_time::DateTimeAsMicroseconds;
use rust_extensions::Logger;
use std::sync::Arc;
use std::time::{Duration, Instant};
use tokio::io::{AsyncRead, AsyncWrite};
use tokio::sync::mpsc::{self, UnboundedSender};
use tokio::sync::watch;
use tokio::task::JoinHandle;
use tokio_tungstenite::tungstenite::Message;
use tokio_tungstenite::WebSocketStream;

const PROCESS: &str = "BrandSocketApiClient";

/// The server opens the brand's trading session during the handshake (1-7 s normally) and gives
/// up after 30 s; a little more on our side.
const HANDSHAKE_TIMEOUT: Duration = Duration::from_secs(35);
/// How long [`BrandSocketApiClient::disconnect`] waits for the connection loop to finish.
const STOP_TIMEOUT: Duration = Duration::from_secs(5);

#[async_trait::async_trait]
pub trait BrandSocketApiConfig {
    /// Brand Socket host, e.g. `https://brand-socket-api-1.tradelocker.com`; any path is ignored.
    async fn get_server_url(&self) -> String;
    async fn get_api_key(&self) -> String;
    async fn get_account_type(&self) -> AccountType;
    /// Sent as `User-Agent`; TradeLocker support finds our client by it in their logs.
    async fn get_user_agent(&self) -> String {
        format!("trade-locker-connector/{}", env!("CARGO_PKG_VERSION"))
    }
    /// How long an accepted connection may go without `SyncEnd` before it is dropped and
    /// reconnected. The snapshot normally takes seconds.
    async fn get_sync_timeout(&self) -> Duration {
        Duration::from_secs(120)
    }
}

/// Brand Socket client: one connection per brand API key and account type, reconnected by the
/// policy of AGENTS.md (TradeLocker/brand-socket-api-docs), stopped for good after `disconnected`
/// or a handshake error.
pub struct BrandSocketApiClient {
    config: Arc<dyn BrandSocketApiConfig + Send + Sync>,
    inner: Arc<BrandSocketApiInner>,
    stop_sender: watch::Sender<bool>,
    task: std::sync::Mutex<Option<JoinHandle<()>>>,
}

impl BrandSocketApiClient {
    pub fn new(
        handler: Arc<dyn BrandSocketApiEventHandler + Send + Sync>,
        config: Arc<dyn BrandSocketApiConfig + Send + Sync>,
        logger: Arc<dyn Logger + Send + Sync + 'static>,
    ) -> Self {
        let (stop_sender, _) = watch::channel(false);

        Self {
            config,
            inner: Arc::new(BrandSocketApiInner::new(handler, logger)),
            stop_sender,
            task: Default::default(),
        }
    }

    /// Starts connecting in the background; returns at once. Use [`Self::wait_until_sync_ended`]
    /// to wait for the first snapshot.
    pub async fn connect(&self) -> Result<(), String> {
        // Kept from the previous client: other crates of the process may rely on a process-wide
        // rustls provider being installed. Our own TLS config names its provider explicitly.
        let _ = rustls::crypto::ring::default_provider().install_default();

        let mut task = self.task.lock().expect("impossible: critical section is short");

        if task.is_some() {
            return Err("Already started".to_string());
        }

        let (dispatch_sender, dispatch_receiver) = mpsc::unbounded_channel();
        tokio::spawn(self.inner.clone().dispatch_loop(dispatch_receiver));

        let connection_loop = ConnectionLoop {
            config: self.config.clone(),
            inner: self.inner.clone(),
            dispatch: dispatch_sender,
            stop: self.stop_sender.subscribe(),
        };
        task.replace(tokio::spawn(connection_loop.run()));

        Ok(())
    }

    /// Stops the client; it does not reconnect afterwards.
    pub async fn disconnect(&self) -> Result<(), String> {
        self.inner.set_stop_reason(BrandSocketStopReason::Requested);
        self.stop_sender.send_replace(true);

        let task = self
            .task
            .lock()
            .expect("impossible: critical section is short")
            .take();

        if let Some(task) = task {
            if tokio::time::timeout(STOP_TIMEOUT, task).await.is_err() {
                return Err(format!("Connection loop did not stop within {STOP_TIMEOUT:?}"));
            }
        }

        Ok(())
    }

    /// The server accepted the current connection and it is open.
    pub async fn is_connected(&self) -> bool {
        self.inner.is_connected()
    }

    /// Waits until the handler has processed the snapshot of the current connection.
    pub async fn wait_until_sync_ended(&self, timeout: Duration) -> Result<(), String> {
        self.inner.wait_until_sync_ended(timeout).await
    }

    pub fn get_last_event_timestamp(&self) -> Option<DateTimeAsMicroseconds> {
        self.inner.get_last_event_timestamp()
    }

    /// Set once the client stopped for good; it then needs a human or a new client.
    pub fn get_stop_reason(&self) -> Option<BrandSocketStopReason> {
        self.inner.get_stop_reason()
    }
}

struct ConnectionLoop {
    config: Arc<dyn BrandSocketApiConfig + Send + Sync>,
    inner: Arc<BrandSocketApiInner>,
    dispatch: UnboundedSender<Dispatch>,
    stop: watch::Receiver<bool>,
}

/// How one connection ended.
#[derive(Default)]
struct SessionEnd {
    /// The last `connection` status received before the close.
    last_status: Option<ConnectionStatus>,
    /// The snapshot arrived up to `SyncEnd`.
    synced: bool,
    stop_requested: bool,
    /// What closed it, for metrics; every close path sets it.
    reason: Option<SessionEndReason>,
    /// What closed it, for the log.
    cause: String,
    /// From the accepted `connected` status to the close.
    accepted_for: Option<Duration>,
}

impl SessionEnd {
    fn closed(reason: SessionEndReason, cause: String) -> Self {
        Self {
            reason: Some(reason),
            cause,
            stop_requested: reason == SessionEndReason::StopRequested,
            ..Default::default()
        }
    }

    fn close(&mut self, reason: SessionEndReason, cause: String) {
        self.reason = Some(reason);
        self.cause = cause;
        self.stop_requested = reason == SessionEndReason::StopRequested;
    }

    fn info(&self) -> SessionEndInfo {
        SessionEndInfo {
            reason: self.reason.unwrap_or(SessionEndReason::Unknown),
            synced: self.synced,
            accepted_for: self.accepted_for,
            last_status_code: self.last_status.as_ref().map(|status| status.code.clone()),
        }
    }
}

impl ConnectionLoop {
    async fn run(mut self) {
        let mut schedule = ReconnectSchedule::new();

        loop {
            if *self.stop.borrow() {
                break;
            }

            let session = self.inner.start_session();
            schedule.on_handshake(Instant::now());

            let end = self.connect_and_run(session).await;
            let _ = self.dispatch.send(Dispatch::SessionEnded(end.info()));

            if end.stop_requested {
                break;
            }

            if end.synced {
                schedule.on_healthy();
            }

            let after = after_close(end.last_status.as_ref());

            if let AfterClose::Stop(reason) = after {
                self.inner.logger().write_error(
                    PROCESS.to_string(),
                    format!("Brand Socket stopped, not reconnecting: {reason}. Closed by: {}", end.cause),
                    None,
                );
                self.inner.set_stop_reason(reason);
                break;
            }

            let delay = schedule.next_delay(&after, Instant::now(), jitter());
            self.inner.logger().write_warning(
                PROCESS.to_string(),
                format!(
                    "Brand Socket closed ({}; last status: {}), reconnecting in {:?}",
                    end.cause,
                    end.last_status
                        .as_ref()
                        .map(|status| status.code.as_str())
                        .unwrap_or("none"),
                    delay
                ),
                None,
            );

            if self.sleep_unless_stopped(delay).await {
                break;
            }
        }
    }

    /// Returns `true` if a stop was requested while sleeping.
    async fn sleep_unless_stopped(&mut self, delay: Duration) -> bool {
        tokio::select! {
            _ = tokio::time::sleep(delay) => false,
            _ = wait_for_stop(&mut self.stop) => true,
        }
    }

    async fn connect_and_run(&mut self, session: u64) -> SessionEnd {
        let server_url = self.config.get_server_url().await;
        let account_type = self.config.get_account_type().await;

        let address = match transport::socket_address(&server_url, &account_type) {
            Ok(address) => address,
            Err(err) => return SessionEnd::closed(SessionEndReason::ConnectFailed, err),
        };

        let api_key = self.config.get_api_key().await;
        let user_agent = self.config.get_user_agent().await;
        let sync_timeout = self.config.get_sync_timeout().await;

        let stream = tokio::select! {
            result = transport::connect(&address, &api_key, &user_agent) => result,
            _ = wait_for_stop(&mut self.stop) => {
                return SessionEnd::closed(SessionEndReason::StopRequested, "stop requested".to_string());
            }
        };

        match stream {
            Ok(BrandSocketStream::Tls(ws)) => self.run_session(ws, session, sync_timeout).await,
            Ok(BrandSocketStream::Plain(ws)) => self.run_session(ws, session, sync_timeout).await,
            Err(err) => SessionEnd::closed(SessionEndReason::ConnectFailed, err),
        }
    }

    async fn run_session<S>(
        &mut self,
        mut ws: WebSocketStream<S>,
        session: u64,
        sync_timeout: Duration,
    ) -> SessionEnd
    where
        S: AsyncRead + AsyncWrite + Unpin,
    {
        let mut end = SessionEnd::default();
        let mut accepted = false;
        let mut accepted_at = Instant::now();
        let started = Instant::now();
        // Until the Engine.IO open packet tells us the ping settings.
        let mut silence_timeout = HANDSHAKE_TIMEOUT;

        loop {
            if !accepted && started.elapsed() > HANDSHAKE_TIMEOUT {
                end.close(
                    SessionEndReason::HandshakeTimeout,
                    format!("no `connected` within {HANDSHAKE_TIMEOUT:?}"),
                );
                break;
            }

            if accepted && !end.synced && accepted_at.elapsed() > sync_timeout {
                end.close(
                    SessionEndReason::SyncTimeout,
                    format!("no SyncEnd within {sync_timeout:?}"),
                );
                break;
            }

            let next = tokio::select! {
                next = tokio::time::timeout(silence_timeout, ws.next()) => next,
                _ = wait_for_stop(&mut self.stop) => {
                    let _ = ws.send(Message::text(socket_io::disconnect_namespace())).await;
                    let _ = ws.close(None).await;
                    end.close(SessionEndReason::StopRequested, "stop requested".to_string());
                    break;
                }
            };

            let message = match next {
                Err(_) if !accepted => {
                    // Silent before `connected`: the handshake did not complete.
                    end.close(
                        SessionEndReason::HandshakeTimeout,
                        format!("no frame for {silence_timeout:?} before `connected`"),
                    );
                    break;
                }
                Err(_) => {
                    end.close(
                        SessionEndReason::Silence,
                        format!("no frame for {silence_timeout:?}"),
                    );
                    break;
                }
                Ok(None) => {
                    end.close(SessionEndReason::StreamEnded, "stream ended".to_string());
                    break;
                }
                Ok(Some(Err(err))) => {
                    end.close(
                        SessionEndReason::WebSocketError,
                        format!("WebSocket error: {err}"),
                    );
                    break;
                }
                Ok(Some(Ok(message))) => message,
            };

            let text = match message {
                Message::Text(text) => text,
                Message::Ping(_) => {
                    // tungstenite queues the pong; flush sends it.
                    let _ = ws.flush().await;
                    continue;
                }
                Message::Close(frame) => {
                    end.close(
                        SessionEndReason::WebSocketClosed,
                        format!("WebSocket close {frame:?}"),
                    );
                    break;
                }
                Message::Binary(_) | Message::Pong(_) | Message::Frame(_) => continue,
            };

            let packet = match socket_io::parse(text.as_str()) {
                Ok(packet) => packet,
                Err(err) => {
                    self.inner.logger().write_error(
                        PROCESS.to_string(),
                        format!("Unparsable frame: {err}. Frame: {}", text.as_str()),
                        None,
                    );
                    continue;
                }
            };

            match packet {
                Packet::Open(open) => {
                    silence_timeout = open.silence_timeout();
                    if let Err(err) = ws.send(Message::text(socket_io::connect_namespace())).await {
                        end.close(
                            SessionEndReason::SendFailed,
                            format!("Failed to join namespace: {err}"),
                        );
                        break;
                    }
                }
                Packet::Ping => {
                    if let Err(err) = ws.send(Message::text(socket_io::pong())).await {
                        end.close(
                            SessionEndReason::SendFailed,
                            format!("Failed to send pong: {err}"),
                        );
                        break;
                    }
                }
                Packet::Close => {
                    end.close(
                        SessionEndReason::EngineIoClosed,
                        "Engine.IO close".to_string(),
                    );
                    break;
                }
                Packet::Message(SocketPacket::Disconnect) => {
                    end.close(
                        SessionEndReason::NamespaceClosed,
                        "namespace closed by the server".to_string(),
                    );
                    break;
                }
                Packet::Message(SocketPacket::ConnectError(body)) => {
                    end.close(
                        SessionEndReason::NamespaceRefused,
                        format!("namespace refused: {body}"),
                    );
                    break;
                }
                Packet::Message(SocketPacket::Event { name, payload }) => match name.as_str() {
                    "stream" => {
                        self.inner.touch_last_event();
                        let event = BrandSocketEventDeserialized::deserialize(&payload);
                        let first_sync_end = is_sync_end(&event) && !end.synced;
                        let _ = self.dispatch.send(Dispatch::Stream { session, event });
                        if first_sync_end {
                            end.synced = true;
                            // Queued after the SyncEnd event, so the handler sees them in order.
                            let _ = self.dispatch.send(Dispatch::SyncEnded {
                                session,
                                after_accepted: accepted_at.elapsed(),
                            });
                        }
                    }
                    "connection" => match serde_json::from_str::<ConnectionStatus>(&payload) {
                        Ok(status) => {
                            if status.is_connected() && !accepted {
                                accepted = true;
                                accepted_at = Instant::now();
                                self.inner.set_connected(true);
                                let _ = self.dispatch.send(Dispatch::Connected { session });
                            }

                            end.last_status = Some(status.clone());
                            let _ = self.dispatch.send(Dispatch::Status(status));
                        }
                        Err(err) => self.inner.logger().write_error(
                            PROCESS.to_string(),
                            format!("Unparsable connection status: {err}. Payload: {payload}"),
                            None,
                        ),
                    },
                    // Quotes and anything added later: not used.
                    _ => {}
                },
                Packet::Message(SocketPacket::Connect)
                | Packet::Message(SocketPacket::Ack)
                | Packet::Pong
                | Packet::Ignored => {}
            }
        }

        if accepted {
            end.accepted_for = Some(accepted_at.elapsed());
            self.inner.set_connected(false);
            let _ = self.dispatch.send(Dispatch::Disconnected);
        }

        end
    }
}

/// Resolves once a stop is requested. The `watch::Ref` is dropped here, so callers do not hold a
/// lock guard across their own awaits.
async fn wait_for_stop(stop: &mut watch::Receiver<bool>) {
    let _ = stop.wait_for(|stop| *stop).await;
}

fn is_sync_end(event: &BrandSocketEventDeserialized) -> bool {
    matches!(
        &event.result,
        Ok(super::models::BrandSocketEvent::Property(message)) if message.name == "SyncEnd"
    )
}
