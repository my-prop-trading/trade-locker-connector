//! Connects to the Brand Socket and prints connection statuses and event counts.
//!
//!   TRADE_LOCKER_API_KEY=<brand key> \
//!   TRADE_LOCKER_SOCKET_URL=https://brand-socket-api-dev-1.tradelocker.com \
//!   TRADE_LOCKER_ACCOUNT_TYPE=LIVE RUN_SECONDS=120 PRINT_PAYLOADS=1 \
//!   cargo run --example brand_socket_example
//!
//! Only one connection per brand key and account type is allowed: a running service with the
//! same key is replaced by this example, and the other way round.

use std::collections::{BTreeMap, HashMap};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};
use trade_locker_connector::brand_socket::api_client::{
    BrandSocketApiClient, BrandSocketApiConfig,
};
use trade_locker_connector::brand_socket::callback::BrandSocketApiEventHandler;
use trade_locker_connector::brand_socket::connection_policy::ConnectionStatus;
use trade_locker_connector::brand_socket::models::BrandSocketEvent;
use trade_locker_connector::models::AccountType;

#[tokio::main]
async fn main() {
    let api_key = std::env::var("TRADE_LOCKER_API_KEY").expect("set TRADE_LOCKER_API_KEY");
    let server_url = std::env::var("TRADE_LOCKER_SOCKET_URL")
        .unwrap_or_else(|_| "https://brand-socket-api-dev-1.tradelocker.com".to_string());
    let account_type = match std::env::var("TRADE_LOCKER_ACCOUNT_TYPE").as_deref() {
        Ok("DEMO") => AccountType::Demo,
        _ => AccountType::Live,
    };
    let run_seconds: u64 = std::env::var("RUN_SECONDS")
        .ok()
        .and_then(|value| value.parse().ok())
        .unwrap_or(60);

    let handler = Arc::new(ExampleBrandSocketApiEventHandler {
        started: Instant::now(),
        print_payloads: std::env::var("PRINT_PAYLOADS").is_ok(),
        counts: Default::default(),
    });
    let config = Arc::new(ExampleBrandSocketApiConfig {
        server_url,
        api_key,
        account_type,
    });
    let brand_api = BrandSocketApiClient::new(handler.clone(), config, Arc::new(ConsoleLogger));
    brand_api.connect().await.unwrap();

    match brand_api.wait_until_sync_ended(Duration::from_secs(60)).await {
        Ok(()) => println!("SyncEnd after {:?}", handler.started.elapsed()),
        Err(err) => println!("No SyncEnd: {err}"),
    }

    tokio::time::sleep(Duration::from_secs(run_seconds)).await;

    println!("events: {:?}", handler.counts.lock().unwrap());
    println!("stop reason: {:?}", brand_api.get_stop_reason());
    brand_api.disconnect().await.unwrap();
}

pub struct ExampleBrandSocketApiConfig {
    pub server_url: String,
    pub api_key: String,
    pub account_type: AccountType,
}

#[async_trait::async_trait]
impl BrandSocketApiConfig for ExampleBrandSocketApiConfig {
    async fn get_server_url(&self) -> String {
        self.server_url.clone()
    }

    async fn get_api_key(&self) -> String {
        self.api_key.clone()
    }

    async fn get_account_type(&self) -> AccountType {
        self.account_type.clone()
    }

    async fn get_user_agent(&self) -> String {
        "trade-locker-connector-example".to_string()
    }
}

pub struct ExampleBrandSocketApiEventHandler {
    started: Instant,
    print_payloads: bool,
    counts: Mutex<BTreeMap<&'static str, usize>>,
}

#[async_trait::async_trait]
impl BrandSocketApiEventHandler for ExampleBrandSocketApiEventHandler {
    async fn on_event(&self, event: BrandSocketEvent, payload: &str) {
        let message_type = event.get_message_type();
        *self.counts.lock().unwrap().entry(message_type).or_default() += 1;

        if self.print_payloads && message_type != "AccountStatus" {
            println!("{:>7.1}s {payload}", self.started.elapsed().as_secs_f64());
        }
    }

    async fn on_connected(&self) {
        println!("{:>7.1}s on_connected", self.started.elapsed().as_secs_f64());
    }

    async fn on_disconnected(&self) {
        println!("{:>7.1}s on_disconnected", self.started.elapsed().as_secs_f64());
    }

    async fn on_connection_status(&self, status: &ConnectionStatus) {
        println!(
            "{:>7.1}s connection: {} {} ({})",
            self.started.elapsed().as_secs_f64(),
            status.status,
            status.code,
            status.message
        );
    }
}

pub struct ConsoleLogger;

impl rust_extensions::Logger for ConsoleLogger {
    fn write_info(&self, _process: String, message: String, _ctx: Option<HashMap<String, String>>) {
        println!("INFO:");
        println!("{}", message);
        println!("===========================");
    }

    fn write_warning(
        &self,
        _process: String,
        message: String,
        _ctx: Option<HashMap<String, String>>,
    ) {
        println!("WARNING:");
        println!("{}", message);
        println!("===========================");
    }

    fn write_error(
        &self,
        _process: String,
        message: String,
        _ctx: Option<HashMap<String, String>>,
    ) {
        println!("ERROR:");
        println!("{}", message);
        println!("===========================");
    }

    fn write_fatal_error(
        &self,
        _process: String,
        message: String,
        _ctx: Option<HashMap<String, String>>,
    ) {
        println!("FATAL ERROR:");
        println!("{}", message);
        println!("===========================");
    }

    fn write_debug_info(
        &self,
        _process: String,
        message: String,
        _ctx: Option<HashMap<String, String>>,
    ) {
        println!("DEBUG:");
        println!("{}", message);
        println!("===========================");
    }
}
