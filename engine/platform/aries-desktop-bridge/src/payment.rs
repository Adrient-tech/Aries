//! Payment Request hook. The window shell installs a handler that shows the
//! payment sheet (card form) and returns what the user entered or `None` if
//! they closed it. The handler runs on the bridge worker thread and may block
//! until the user answers. With no handler installed, `PaymentRequest.show()`
//! rejects with NotSupportedError; there is no fake sheet.
//!
//! Request passed to the handler (JSON): `{ origin, methodData: [{supportedMethods, data}],
//! total: {label, amount: {currency, value}}, displayItems: [...], options: {requestPayerName, ...} }`.
//! Handler answer: `{ methodName: "basic-card", details: { cardholderName, cardNumber, expiryMonth,
//! expiryYear, cardSecurityCode, billingAddress }, payerName, payerEmail, payerPhone }`.

use crate::error::{Error, Result};
use parking_lot::Mutex;
use serde_json::{Value, json};
use std::sync::Arc;

pub type Handler = dyn Fn(&Value) -> Option<Value> + Send + Sync;

static HANDLER: Mutex<Option<Arc<Handler>>> = Mutex::new(None);

pub fn set_handler(handler: impl Fn(&Value) -> Option<Value> + Send + Sync + 'static) {
    *HANDLER.lock() = Some(Arc::new(handler));
}

pub fn available() -> bool {
    HANDLER.lock().is_some()
}

/// `args`: the request described above (the origin is filled in by the caller).
pub fn show(args: &Value) -> Result<Value> {
    let handler = HANDLER.lock().clone().ok_or_else(|| Error::unavailable("This browser has no payment sheet installed"))?;
    match handler(args) {
        Some(response) => Ok(response),
        None => Err(Error::cancelled("The user closed the payment sheet")),
    }
}

pub fn can_make(_args: &Value) -> Result<Value> {
    Ok(json!(available()))
}
