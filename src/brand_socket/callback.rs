use super::connection_policy::{BrandSocketStopReason, ConnectionStatus};
use super::models::*;
use super::session_end::SessionEndInfo;
use rust_extensions::date_time::DateTimeAsMicroseconds;
use rust_extensions::Logger;
use std::sync::atomic::Ordering::Relaxed;
use std::sync::atomic::{AtomicBool, AtomicI64, AtomicU64};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};
use tokio::sync::mpsc::UnboundedReceiver;

#[async_trait::async_trait]
pub trait BrandSocketApiEventHandler {
    /// `payload` is the raw frame the event was parsed from, fields the model drops included.
    async fn on_event(&self, event: BrandSocketEvent, payload: &str);
    /// The server accepted the handshake (`connection` with code `connected`); a snapshot follows.
    async fn on_connected(&self);
    /// A connection that was accepted has closed. The client reconnects on its own unless
    /// [`super::api_client::BrandSocketApiClient::get_stop_reason`] says it stopped.
    async fn on_disconnected(&self);
    /// Every status of the Socket.IO `connection` event: handshake result, `shutdown`,
    /// `disconnected`, errors.
    async fn on_connection_status(&self, _status: &ConnectionStatus) {}
    /// The current connection's snapshot arrived up to `SyncEnd`, `after_accepted` the server
    /// accepted it. Called once per connection, after `on_event` for `SyncEnd`.
    async fn on_sync_ended(&self, _after_accepted: Duration) {}
    /// A connection attempt or session ended, whatever the cause, including attempts the server
    /// never accepted and stops requested by us. Called after `on_disconnected`.
    async fn on_session_ended(&self, _end: &SessionEndInfo) {}
}

/// Work for the handler, delivered in the order the socket produced it.
pub(crate) enum Dispatch {
    Connected { session: u64 },
    Status(ConnectionStatus),
    Stream {
        session: u64,
        event: BrandSocketEventDeserialized,
    },
    SyncEnded {
        session: u64,
        after_accepted: Duration,
    },
    Disconnected,
    SessionEnded(SessionEndInfo),
}

pub struct BrandSocketApiInner {
    handler: Arc<dyn BrandSocketApiEventHandler + Send + Sync + 'static>,
    logger: Arc<dyn Logger + Send + Sync + 'static>,
    /// The current connection was accepted by the server and has not closed.
    connected: AtomicBool,
    /// Incremented on every connection attempt, so a `SyncEnd` of an old connection still queued
    /// for the handler cannot mark the new one as synced.
    session: AtomicU64,
    /// The handler has processed the snapshot of the current connection up to `SyncEnd`.
    sync_ended: AtomicBool,
    last_event_timestamp: AtomicI64,
    stop_reason: Mutex<Option<BrandSocketStopReason>>,
}

impl BrandSocketApiInner {
    pub fn new(
        handler: Arc<dyn BrandSocketApiEventHandler + Send + Sync + 'static>,
        logger: Arc<dyn Logger + Send + Sync + 'static>,
    ) -> Self {
        Self {
            handler,
            logger,
            connected: AtomicBool::new(false),
            session: AtomicU64::new(0),
            sync_ended: AtomicBool::new(false),
            last_event_timestamp: Default::default(),
            stop_reason: Mutex::new(None),
        }
    }

    pub fn is_connected(&self) -> bool {
        self.connected.load(Relaxed)
    }

    pub async fn wait_until_sync_ended(&self, timeout: Duration) -> Result<(), String> {
        let instant = Instant::now();

        loop {
            if self.is_connected() && self.sync_ended.load(Relaxed) {
                return Ok(());
            }

            if let Some(reason) = self.get_stop_reason() {
                return Err(format!("Stopped: {reason}"));
            }

            if instant.elapsed() > timeout {
                return Err(format!("Timeout {:?}", timeout));
            }

            tokio::time::sleep(Duration::from_millis(250)).await;
        }
    }

    pub fn get_last_event_timestamp(&self) -> Option<DateTimeAsMicroseconds> {
        let last_event_timestamp = self.last_event_timestamp.load(Relaxed);

        if last_event_timestamp <= 0 {
            None
        } else {
            Some(DateTimeAsMicroseconds::from(last_event_timestamp))
        }
    }

    pub fn get_stop_reason(&self) -> Option<BrandSocketStopReason> {
        self.stop_reason
            .lock()
            .expect("impossible: critical section is short")
            .clone()
    }

    pub(crate) fn set_stop_reason(&self, reason: BrandSocketStopReason) {
        self.stop_reason
            .lock()
            .expect("impossible: critical section is short")
            .get_or_insert(reason);
    }

    pub(crate) fn logger(&self) -> &Arc<dyn Logger + Send + Sync + 'static> {
        &self.logger
    }

    /// A new connection attempt starts: its snapshot has not arrived yet.
    pub(crate) fn start_session(&self) -> u64 {
        self.sync_ended.store(false, Relaxed);
        self.session.fetch_add(1, Relaxed) + 1
    }

    pub(crate) fn set_connected(&self, connected: bool) {
        self.connected.store(connected, Relaxed);
    }

    pub(crate) fn touch_last_event(&self) {
        self.last_event_timestamp
            .store(DateTimeAsMicroseconds::now().unix_microseconds, Relaxed);
    }

    /// Runs the handler for queued work until the client stops and the queue drains.
    pub(crate) async fn dispatch_loop(self: Arc<Self>, mut receiver: UnboundedReceiver<Dispatch>) {
        while let Some(dispatch) = receiver.recv().await {
            match dispatch {
                Dispatch::Connected { session } => {
                    if self.is_current(session) {
                        self.handler.on_connected().await;
                    }
                }
                Dispatch::Status(status) => self.handler.on_connection_status(&status).await,
                Dispatch::Stream { session, event } => self.on_stream(session, event).await,
                Dispatch::SyncEnded {
                    session,
                    after_accepted,
                } => {
                    if self.is_current(session) {
                        self.handler.on_sync_ended(after_accepted).await;
                    }
                }
                Dispatch::Disconnected => self.handler.on_disconnected().await,
                Dispatch::SessionEnded(end) => self.handler.on_session_ended(&end).await,
            }
        }
    }

    fn is_current(&self, session: u64) -> bool {
        self.session.load(Relaxed) == session
    }

    async fn on_stream(&self, session: u64, event: BrandSocketEventDeserialized) {
        let payload = event.payload;

        match event.result {
            Ok(event) => {
                let is_sync_end = matches!(
                    &event,
                    BrandSocketEvent::Property(message) if message.name == "SyncEnd"
                );

                self.handler.on_event(event, &payload).await;

                // After the handler, so `wait_until_sync_ended` means the snapshot is processed.
                if is_sync_end && self.is_current(session) {
                    self.sync_ended.store(true, Relaxed);
                }
            }
            Err(BrandSocketEventDeserializeErr::NotSupported(err)) => self.logger.write_warning(
                "BrandSocketApiInner.on_stream".to_string(),
                format!("Not supported event: {}", err),
                None,
            ),
            Err(BrandSocketEventDeserializeErr::Serde(err)) => self.logger.write_error(
                "BrandSocketApiInner.on_stream".to_string(),
                format!("Failed to deserialize: {}. Payload: {}", err, payload),
                None,
            ),
        }
    }
}
