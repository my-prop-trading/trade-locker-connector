//! TLS + WebSocket connection to the Brand Socket.

use crate::models::AccountType;
use std::sync::{Arc, OnceLock};
use std::time::Duration;
use tokio::net::TcpStream;
use tokio_rustls::client::TlsStream;
use tokio_tungstenite::tungstenite::client::IntoClientRequest;
use tokio_tungstenite::tungstenite::http::{header::USER_AGENT, HeaderValue};
use tokio_tungstenite::WebSocketStream;

const SOCKET_IO_PATH: &str = "/brand-api/socket.io/";
const API_KEY_HEADER: &str = "brand-api-key";

/// TCP connect, TLS and the WebSocket upgrade together; the Socket.IO handshake has its own
/// deadline.
const CONNECT_TIMEOUT: Duration = Duration::from_secs(15);

pub enum BrandSocketStream {
    Tls(WebSocketStream<TlsStream<TcpStream>>),
    Plain(WebSocketStream<TcpStream>),
}

#[derive(Debug, PartialEq)]
pub struct SocketAddress {
    pub secure: bool,
    pub host: String,
    pub port: u16,
    /// Full WebSocket URL, query included.
    pub url: String,
}

/// Builds the Socket.IO URL from the configured server URL.
///
/// Accepts `https://host`, `wss://host`, `http://host` or `ws://host`, with or without a port or a
/// trailing slash; any path in the setting is ignored.
pub fn socket_address(server_url: &str, account_type: &AccountType) -> Result<SocketAddress, String> {
    let uri: http::Uri = server_url
        .trim()
        .parse()
        .map_err(|err| format!("Invalid Brand Socket server url {server_url:?}: {err}"))?;

    let secure = match uri.scheme_str() {
        Some("https") | Some("wss") => true,
        Some("http") | Some("ws") => false,
        other => return Err(format!("Unsupported Brand Socket url scheme {other:?}")),
    };

    let host = uri
        .host()
        .ok_or_else(|| format!("Brand Socket server url {server_url:?} has no host"))?
        .to_string();
    let port = uri.port_u16().unwrap_or(if secure { 443 } else { 80 });
    let ws_scheme = if secure { "wss" } else { "ws" };
    let authority = match uri.port_u16() {
        Some(port) => format!("{host}:{port}"),
        None => host.clone(),
    };

    Ok(SocketAddress {
        secure,
        url: format!(
            "{ws_scheme}://{authority}{SOCKET_IO_PATH}?EIO=4&transport=websocket&type={account_type}"
        ),
        host,
        port,
    })
}

pub async fn connect(
    address: &SocketAddress,
    api_key: &str,
    user_agent: &str,
) -> Result<BrandSocketStream, String> {
    tokio::time::timeout(CONNECT_TIMEOUT, connect_inner(address, api_key, user_agent))
        .await
        .map_err(|_| format!("Connect timeout {CONNECT_TIMEOUT:?}"))?
}

async fn connect_inner(
    address: &SocketAddress,
    api_key: &str,
    user_agent: &str,
) -> Result<BrandSocketStream, String> {
    let mut request = address
        .url
        .as_str()
        .into_client_request()
        .map_err(|err| format!("Invalid request: {err}"))?;
    let headers = request.headers_mut();
    headers.insert(
        API_KEY_HEADER,
        HeaderValue::from_str(api_key).map_err(|_| "Invalid API key header value".to_string())?,
    );
    headers.insert(
        USER_AGENT,
        HeaderValue::from_str(user_agent)
            .map_err(|_| format!("Invalid User-Agent {user_agent:?}"))?,
    );

    let tcp = TcpStream::connect((address.host.as_str(), address.port))
        .await
        .map_err(|err| format!("TCP connect to {}:{}: {err}", address.host, address.port))?;
    // Socket.IO frames are small and latency matters more than throughput.
    let _ = tcp.set_nodelay(true);

    if !address.secure {
        let (ws, _) = tokio_tungstenite::client_async(request, tcp)
            .await
            .map_err(|err| format!("WebSocket handshake: {err}"))?;
        return Ok(BrandSocketStream::Plain(ws));
    }

    let server_name = rustls::pki_types::ServerName::try_from(address.host.clone())
        .map_err(|err| format!("Invalid TLS server name {:?}: {err}", address.host))?;
    let tls = tls_connector()?
        .connect(server_name, tcp)
        .await
        .map_err(|err| format!("TLS handshake with {}: {err}", address.host))?;
    let (ws, _) = tokio_tungstenite::client_async(request, tls)
        .await
        .map_err(|err| format!("WebSocket handshake: {err}"))?;

    Ok(BrandSocketStream::Tls(ws))
}

/// One TLS configuration per process; the ring provider is set explicitly, so this does not depend
/// on which process-wide rustls provider other crates installed.
fn tls_connector() -> Result<tokio_rustls::TlsConnector, String> {
    static CONFIG: OnceLock<Result<Arc<rustls::ClientConfig>, String>> = OnceLock::new();

    let config = CONFIG.get_or_init(|| {
        let mut roots = rustls::RootCertStore::empty();
        roots.extend(webpki_roots::TLS_SERVER_ROOTS.iter().cloned());

        rustls::ClientConfig::builder_with_provider(Arc::new(
            rustls::crypto::ring::default_provider(),
        ))
        .with_safe_default_protocol_versions()
        .map(|builder| {
            Arc::new(
                builder
                    .with_root_certificates(roots)
                    .with_no_client_auth(),
            )
        })
        .map_err(|err| format!("TLS config: {err}"))
    });

    config
        .clone()
        .map(tokio_rustls::TlsConnector::from)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn url_from_https_host() {
        let address = socket_address("https://brand-socket-api-1.tradelocker.com", &AccountType::Live)
            .unwrap();

        assert_eq!(
            address,
            SocketAddress {
                secure: true,
                host: "brand-socket-api-1.tradelocker.com".to_string(),
                port: 443,
                url: "wss://brand-socket-api-1.tradelocker.com/brand-api/socket.io/?EIO=4&transport=websocket&type=LIVE".to_string(),
            }
        );
    }

    #[test]
    fn url_from_wss_with_path_and_slash() {
        let address = socket_address(
            "wss://api-dev.tradelocker.com/brand-api/socket.io/",
            &AccountType::Demo,
        )
        .unwrap();

        assert_eq!(
            address.url,
            "wss://api-dev.tradelocker.com/brand-api/socket.io/?EIO=4&transport=websocket&type=DEMO"
        );
    }

    #[test]
    fn url_with_port_and_plain_scheme() {
        let address = socket_address("http://127.0.0.1:8080", &AccountType::Live).unwrap();

        assert!(!address.secure);
        assert_eq!(address.port, 8080);
        assert_eq!(
            address.url,
            "ws://127.0.0.1:8080/brand-api/socket.io/?EIO=4&transport=websocket&type=LIVE"
        );
    }

    #[test]
    fn rejects_bad_urls() {
        assert!(socket_address("brand-socket-api-1.tradelocker.com", &AccountType::Live).is_err());
        assert!(socket_address("ftp://host", &AccountType::Live).is_err());
    }
}
