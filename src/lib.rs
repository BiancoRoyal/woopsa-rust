//! # woopsa
//!
//! A pure Rust implementation of the [WOOPSA protocol](https://woopsa.org)
//! (Web Object-Oriented Protocol for Software and Automation), spec v1.2.1.
//!
//! WOOPSA publishes an object model over plain HTTP+JSON: four verbs
//! (`meta`, `read`, `write`, `invoke`), ten value types, and two native
//! extensions (subscriptions and multi-requests).
//!
//! ## Feature flags
//! - `server` — axum-based WOOPSA server
//! - `client` — reqwest-based async WOOPSA client
//! - `tls` — HTTPS for the server, implies `server`
//! - `machinery` — machines as in the OPC UA companion specifications: jobs,
//!   process values, energy, results
//! - default: protocol core only (types, values, paths, links, JSON)
//!
//! ## Exposing your own struct — without inheritance
//!
//! WOOPSA's reference implementations lean on class/interface inheritance; Rust
//! does not need it. Implement [`node::WoopsaNode`] or compose
//! [`object::WoopsaObject`] with getter/setter closures:
//!
//! ```no_run
//! # #[cfg(feature = "server")] {
//! use std::sync::{Arc, Mutex};
//! use woopsa::object::WoopsaObject;
//! use woopsa::value::{WoopsaValue, WoopsaValueType};
//!
//! let counter = Arc::new(Mutex::new(0i64));
//! let reader = Arc::clone(&counter);
//! let writer = Arc::clone(&counter);
//!
//! let mut root = WoopsaObject::root();
//! let mut device = WoopsaObject::new("MyDevice");
//! device.add_property(
//!     "Count",
//!     WoopsaValueType::Integer,
//!     Box::new(move || (*reader.lock().unwrap()).into()),
//!     Box::new(move |v| { *writer.lock().unwrap() = v.as_i64()?; Ok(v) }),
//! );
//! root.add_item(Arc::new(device));
//! # }
//! ```
//!
//! ## Serving and connecting
//!
//! ```no_run
//! # #[cfg(feature = "server")]
//! # async fn serve_example() -> Result<(), Box<dyn std::error::Error>> {
//! use std::sync::{Arc, Mutex};
//! use woopsa::object::WoopsaObject;
//! use woopsa::value::{WoopsaValue, WoopsaValueType};
//! use woopsa::server::{build_router, SubscriptionConfig};
//!
//! let counter = Arc::new(Mutex::new(0i64));
//! let reader = Arc::clone(&counter);
//! let writer = Arc::clone(&counter);
//!
//! let mut root = WoopsaObject::root();
//! let mut device = WoopsaObject::new("MyDevice");
//! device.add_property(
//!     "Count",
//!     WoopsaValueType::Integer,
//!     Box::new(move || (*reader.lock().unwrap()).into()),
//!     Box::new(move |v| { *writer.lock().unwrap() = v.as_i64()?; Ok(v) }),
//! );
//! root.add_item(Arc::new(device));
//!
//! let (state, router) = build_router(root, SubscriptionConfig::default(), true, true);
//! let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await?;
//! woopsa::server::serve_http(listener, router).await?;
//! # Ok(())
//! # }
//! ```
//!
//! ```no_run
//! # #[cfg(feature = "client")]
//! # async fn client_example() -> Result<(), woopsa::WoopsaError> {
//! use woopsa::client::WoopsaClient;
//!
//! let client = WoopsaClient::new("http://localhost:8081/woopsa")?;
//! let temperature = client.read("WeatherStation/Temperature").await?;
//! println!("{}", temperature.as_text());
//! # Ok(())
//! # }
//! ```

#![forbid(unsafe_code)]
#![warn(missing_docs)]

pub mod error;
pub mod link;
pub mod node;
pub mod object;
pub mod path;
pub mod value;

#[cfg(feature = "server")]
mod meta;

#[cfg(feature = "machinery")]
pub mod machinery;

#[cfg(feature = "server")]
pub mod server;

#[cfg(feature = "client")]
pub mod client;

pub use error::{WoopsaError, WoopsaErrorType};
pub use link::WoopsaLink;
pub use node::{ArgumentInfo, MethodMeta, PropertyMeta, WoopsaNode};
pub use object::{MethodHandler, WoopsaObject};
pub use value::{WoopsaValue, WoopsaValueType};

/// Compiles the example of the document.
#[cfg(all(doctest, feature = "server"))]
#[doc = include_str!("../docs/LIMITS.md")]
struct Limits;
