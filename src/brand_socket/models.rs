use chrono::{DateTime, Utc};
use serde_derive::{Deserialize, Serialize};

#[derive(Debug, Serialize, Deserialize)]
struct StreamTypeModel {
    #[serde(rename = "type")]
    pub r#type: String,
}

#[allow(clippy::large_enum_variant)]
#[derive(Debug, Serialize, Deserialize, Clone)]
#[serde(untagged)]
pub enum BrandSocketEvent {
    // Provides updates about the status of an account, such as changes in balance, margin, or account status.
    AccountStatus(AccountStatusMessage),
    // Indicates that the initial synchronization of data is complete. After this, only updates will be sent.
    Property(PropertyMessage),
    // Updates on opening or modifying a positions
    Position(PositionMessage),
    // Sent when a position is closed, providing details of the closure, such as time and realized P&L
    ClosePosition(ClosePositionMessage),
    // Details about new or updated order, allowing you to track pending trades in real-time.
    OpenOrder(OpenOrderMessage),
    // Connection updates and errors
    ConnectionError(ConnectionErrorMessage),
}

pub struct BrandSocketEventDeserialized {
    pub payload: String,
    pub result: Result<BrandSocketEvent, BrandSocketEventDeserializeErr>,
}

pub enum BrandSocketEventDeserializeErr {
    NotSupported(String),
    Serde(serde_json::Error),
}

impl BrandSocketEventDeserialized {
    /// Parses one payload of the Socket.IO `stream` event.
    pub fn deserialize(payload: &str) -> Self {
        let type_model: StreamTypeModel = match serde_json::from_str(payload) {
            Ok(type_model) => type_model,
            Err(err) => {
                return BrandSocketEventDeserialized {
                    result: Err(BrandSocketEventDeserializeErr::Serde(err)),
                    payload: payload.to_string(),
                }
            }
        };

        let result = match type_model.r#type.as_str() {
            id if id == AccountStatusMessage::get_message_type() => {
                match serde_json::from_str(payload) {
                    Ok(event) => Ok(BrandSocketEvent::AccountStatus(event)),
                    Err(err) => Err(BrandSocketEventDeserializeErr::Serde(err)),
                }
            }
            id if id == PropertyMessage::get_message_type() => {
                match serde_json::from_str(payload) {
                    Ok(event) => Ok(BrandSocketEvent::Property(event)),
                    Err(err) => Err(BrandSocketEventDeserializeErr::Serde(err)),
                }
            }
            id if id == PositionMessage::get_message_type() => {
                match serde_json::from_str(payload) {
                    Ok(event) => Ok(BrandSocketEvent::Position(event)),
                    Err(err) => Err(BrandSocketEventDeserializeErr::Serde(err)),
                }
            }
            id if id == ClosePositionMessage::get_message_type() => {
                match serde_json::from_str(payload) {
                    Ok(event) => Ok(BrandSocketEvent::ClosePosition(event)),
                    Err(err) => Err(BrandSocketEventDeserializeErr::Serde(err)),
                }
            }
            id if id == OpenOrderMessage::get_message_type() => {
                match serde_json::from_str(payload) {
                    Ok(event) => Ok(BrandSocketEvent::OpenOrder(event)),
                    Err(err) => Err(BrandSocketEventDeserializeErr::Serde(err)),
                }
            }
            id if id == ConnectionErrorMessage::get_message_type() => {
                match serde_json::from_str(payload) {
                    Ok(event) => Ok(BrandSocketEvent::ConnectionError(event)),
                    Err(err) => Err(BrandSocketEventDeserializeErr::Serde(err)),
                }
            }
            _ => Err(BrandSocketEventDeserializeErr::NotSupported(format!(
                "message type {:?}",
                type_model
            ))),
        };

        BrandSocketEventDeserialized {
            result,
            payload: payload.to_string(),
        }
    }
}

impl BrandSocketEvent {
    pub fn get_message_type(&self) -> &'static str {
        match self {
            BrandSocketEvent::AccountStatus(_) => AccountStatusMessage::get_message_type(),
            BrandSocketEvent::Property(_) => PropertyMessage::get_message_type(),
            BrandSocketEvent::Position(_) => PositionMessage::get_message_type(),
            BrandSocketEvent::ClosePosition(_) => ClosePositionMessage::get_message_type(),
            BrandSocketEvent::OpenOrder(_) => OpenOrderMessage::get_message_type(),
            BrandSocketEvent::ConnectionError(_) => ConnectionErrorMessage::get_message_type(),
        }
    }
}

#[derive(Debug, Serialize, Deserialize, Clone)]
pub struct AccountStatusMessage {
    #[serde(rename = "accountId")]
    pub account_id: String,
    pub currency: String,
    pub balance: Option<String>,
    /// Includes floating profit, unlike `marginAvailable + marginUsed`, which stops at balance.
    pub equity: Option<String>,
    #[serde(rename = "marginAvailable")]
    pub margin_available: Option<String>,
    #[serde(rename = "marginUsed")]
    pub margin_used: Option<String>,
    #[serde(rename = "blockedBalance")]
    pub blocked_balance: Option<String>,
    pub credit: Option<String>,
}

impl AccountStatusMessage {
    pub fn get_message_type() -> &'static str {
        "AccountStatus"
    }
}

#[derive(Debug, Serialize, Deserialize, Clone)]
pub struct PropertyMessage {
    // Name of the property.
    //
    // Allowed values: "SyncEnd"
    pub name: String,
}

impl PropertyMessage {
    pub fn get_message_type() -> &'static str {
        "Property"
    }
}

#[derive(Debug, Serialize, Deserialize, Clone)]
pub struct PositionMessage {
    #[serde(rename = "accountId")]
    pub account_id: String,
    #[serde(rename = "positionId")]
    pub position_id: String,
    /// Number of lots in the position.
    pub lots: String,
    /// Size of each lot.
    #[serde(rename = "lotSize")]
    pub lot_size: Option<String>,
    /// Total number of units in the position.
    pub units: Option<String>,
    pub instrument: String,
    #[serde(rename = "openPrice")]
    pub open_price: String,
    #[serde(rename = "openDateTime")]
    pub open_date_time: DateTime<Utc>,
    #[serde(rename = "openOrderId")]
    pub open_order_id: Option<String>, // it is required by the docs but do not sending
    #[serde(rename = "stopLossOrderId")]
    pub stop_loss_order_id: Option<String>,
    #[serde(rename = "stopLossLimit")]
    pub stop_loss_limit: Option<String>,
    /// Maintenance margin required for the position.
    #[serde(rename = "maintMargin")]
    pub maint_margin: String,
    #[serde(rename = "takeProfitOrderId")]
    pub take_profit_order_id: Option<String>,
    #[serde(rename = "takeProfitLimit")]
    pub take_profit_limit: Option<String>,
    pub side: PositionSide,
    pub fee: Option<String>,
    pub swaps: Option<String>,
}

impl PositionMessage {
    pub fn get_message_type() -> &'static str {
        "Position"
    }
}

#[derive(strum::Display, Debug, Clone, Serialize, Deserialize)]
pub enum PositionSide {
    #[strum(to_string = "BUY")]
    #[serde(rename = "BUY")]
    Buy,
    #[strum(to_string = "SELL")]
    #[serde(rename = "SELL")]
    Sell,
}

#[derive(Debug, Serialize, Deserialize, Clone)]
pub struct ClosePositionMessage {
    #[serde(rename = "positionId")]
    pub positions_id: String,
    #[serde(rename = "closePrice")]
    pub close_price: Option<String>,
    #[serde(rename = "closeDateTime")]
    pub close_date_time: DateTime<Utc>,
}

impl ClosePositionMessage {
    pub fn get_message_type() -> &'static str {
        "ClosePosition"
    }
}

#[derive(Debug, Serialize, Deserialize, Clone)]
pub struct OpenOrderMessage {
    #[serde(rename = "accountId")]
    pub account_id: String,
    #[serde(rename = "orderId")]
    pub order_id: String,
    pub instrument: String,
    pub amount: String,
    #[serde(rename = "lotSize")]
    pub lot_size: String,
    /// Allowed values: "BUY""SELL"
    pub side: String,
    pub price: Option<String>,
    /// `STATUS_NEW`, `STATUS_FILLED`, `STATUS_PENDING_CANCEL`, ...; an open set. Absent on some
    /// updates (e.g. a moved stop loss). Canceled and refused orders are not streamed.
    pub status: Option<String>,
    /// `MARKET`, `LIMIT`, `STOP`, `STOP_LIMIT`, `TRAILING_STOP`, `MANUAL`; an open set.
    #[serde(rename = "orderType")]
    pub order_type: Option<String>,
    /// Time in force: `DAY`, `GTC`, `IOC`, `GTD`, `FOK`.
    pub tif: Option<String>,
    #[serde(rename = "filledAmount")]
    pub filled_amount: Option<String>,
    #[serde(rename = "averageFilledPrice")]
    pub average_filled_price: Option<String>,
    /// Trigger price of stop and stop-limit orders.
    #[serde(rename = "stopPrice")]
    pub stop_price: Option<String>,
    /// Trailing stop offset, `0` when not used.
    #[serde(rename = "trStopOffset")]
    pub trailing_stop_offset: Option<String>,
    /// The position the order belongs to: set on a stop loss or take profit order, and on an
    /// entry order once it filled; absent on a pending entry order.
    #[serde(rename = "positionId")]
    pub position_id: Option<String>,
    /// `true` for an order opening or adding to a position, `false` for one closing it: a
    /// stop loss or take profit order of a position.
    #[serde(rename = "isOpen")]
    pub is_open: Option<bool>,
    /// None when absent or not a valid time.
    #[serde(rename = "createdDateTime", default, deserialize_with = "lenient_time")]
    pub created_date_time: Option<DateTime<Utc>>,
    /// When the message was produced on the server: for an update of a stop loss or take profit
    /// order, the time of the change. None when absent or not a valid time.
    #[serde(rename = "lastUpdate", default, deserialize_with = "lenient_time")]
    pub last_update: Option<DateTime<Utc>>,
}

impl OpenOrderMessage {
    pub fn get_message_type() -> &'static str {
        "OpenOrder"
    }
}

/// A time that does not parse is dropped instead of failing the whole message.
fn lenient_time<'de, D>(deserializer: D) -> Result<Option<DateTime<Utc>>, D::Error>
where
    D: serde::Deserializer<'de>,
{
    let value: Option<serde_json::Value> = serde::Deserialize::deserialize(deserializer)?;

    Ok(value
        .as_ref()
        .and_then(|value| value.as_str())
        .and_then(|value| DateTime::parse_from_rfc3339(value).ok())
        .map(|time| time.with_timezone(&Utc)))
}

#[cfg(test)]
mod open_order_tests {
    use super::*;

    fn parse(payload: &str) -> OpenOrderMessage {
        match BrandSocketEventDeserialized::deserialize(payload).result {
            Ok(BrandSocketEvent::OpenOrder(message)) => message,
            _ => panic!("expected an OpenOrder"),
        }
    }

    #[test]
    fn stop_loss_order_of_a_position() {
        let message = parse(
            r#"{"type":"OpenOrder","accountId":"L#952698","orderId":"360287970193340428","instrument":"EURUSD","amount":"0.01","lotSize":"100000","side":"SELL","price":"1.08","status":"STATUS_NEW","orderType":"STOP","tif":"GTC","filledAmount":"0","averageFilledPrice":"0","trStopOffset":"0","positionId":"360287970190123522","isOpen":false,"createdDateTime":"2026-11-30T13:22:47.954Z","lastUpdate":"2026-11-30T13:22:47.957Z"}"#,
        );

        assert_eq!(message.order_type.as_deref(), Some("STOP"));
        assert_eq!(message.position_id.as_deref(), Some("360287970190123522"));
        assert_eq!(message.trailing_stop_offset.as_deref(), Some("0"));
        assert_eq!(message.is_open, Some(false));
        assert_eq!(
            message.last_update.map(|time| time.timestamp_micros()),
            Some(1_796_044_967_957_000)
        );
    }

    #[test]
    fn moved_stop_loss_has_no_status() {
        let message = parse(
            r#"{"type":"OpenOrder","accountId":"L#952698","orderId":"360287970193340428","instrument":"EURUSD","amount":"0.01","lotSize":"100000","side":"SELL","price":"1.079","orderType":"STOP","tif":"GTC","filledAmount":"0","averageFilledPrice":"0","trStopOffset":"0","positionId":"360287970190123522","isOpen":false,"createdDateTime":"2026-11-30T13:22:47.954Z","lastUpdate":"2026-11-30T13:24:00.726Z"}"#,
        );

        assert_eq!(message.status, None);
        assert_eq!(message.price.as_deref(), Some("1.079"));
    }

    #[test]
    fn invalid_time_is_dropped_not_the_message() {
        let message = parse(
            r#"{"type":"OpenOrder","accountId":"L#952698","orderId":"360287970193340428","instrument":"EURUSD","amount":"0.01","lotSize":"100000","side":"SELL","price":"1.079","orderType":"STOP","positionId":"360287970190123522","isOpen":false,"createdDateTime":"","lastUpdate":1796044967957}"#,
        );

        assert_eq!(message.price.as_deref(), Some("1.079"));
        assert_eq!(message.created_date_time, None);
        assert_eq!(message.last_update, None);
    }

    #[test]
    fn pending_entry_order_without_position() {
        let message = parse(
            r#"{"type":"OpenOrder","accountId":"L#952698","orderId":"1","instrument":"EURUSD","amount":"0.01","lotSize":"100000","side":"BUY","price":"1.07","status":"STATUS_NEW","orderType":"LIMIT","tif":"GTC"}"#,
        );

        assert_eq!(message.position_id, None);
        assert_eq!(message.last_update, None);
    }
}

#[derive(Debug, Serialize, Deserialize, Clone)]
pub struct ConnectionErrorMessage {
    // Allowed values: "ok", "error"
    pub status: Option<String>,
    pub message: Option<String>,
}

impl ConnectionErrorMessage {
    pub fn get_message_type() -> &'static str {
        "ConnectionErrorMessage"
    }
}
