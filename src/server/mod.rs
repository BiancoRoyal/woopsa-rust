//! WOOPSA HTTP server (axum-based, feature `server`).
//!
//! Publishes a root [`crate::node::WoopsaNode`] under `/{prefix}{verb}/…` with
//! the four standard verbs, plus the MultiRequest root method and the
//! SubscriptionService object — matching the C# `WoopsaServer` route model.
//! [`AuthConfig`] adds HTTP Basic authentication, `serve_tls` (feature `tls`)
//! HTTPS.

pub mod auth;
mod connection;
pub mod multirequest;
pub mod resolver;
pub mod routes;
mod sampling;
pub mod subscription;
#[cfg(feature = "tls")]
mod tls;

use std::collections::HashMap;
use std::sync::{Arc, OnceLock};
use std::time::Duration;

use axum::Router;

use crate::error::WoopsaError;
use crate::node::{MethodMeta, PropertyMeta, WoopsaNode};
use crate::object::WoopsaObject;
use crate::value::WoopsaValue;

pub use auth::AuthConfig;
pub use resolver::{Resolved, resolve};
pub use routes::{WoopsaServerState, allow_origins};
pub use subscription::{
    SubscriptionConfig, SubscriptionService, build as build_subscription_service,
};

#[cfg(feature = "tls")]
pub use tls::{generate_self_signed_cert, serve_tls};

/// Default route prefix (C# `DefaultServerPrefix` is "/woopsa/").
pub const DEFAULT_SERVER_PREFIX: &str = "/woopsa";
/// Default port (C# uses 80; we pick a non-privileged default).
pub const DEFAULT_PORT: u16 = 8080;

/// Wrap the property resolver for the subscription service.
#[must_use]
pub fn make_resolver(root: &Arc<dyn WoopsaNode>) -> subscription::PropertyResolver {
    let root = Arc::clone(root);
    Arc::new(move |path: &str| match resolve(&root, path) {
        Ok(Resolved::Property { node, property }) => Some((node, property.to_string())),
        _ => None,
    })
}

/// The user's root plus the native extensions, which win on equal names.
struct PublishedRoot {
    user: Arc<dyn WoopsaNode>,
    /// Holds items and methods only.
    extensions: WoopsaObject,
}

fn merged(mut names: Vec<String>, extensions: Vec<String>) -> Vec<String> {
    names.retain(|name| !extensions.contains(name));
    names.extend(extensions);
    names
}

impl WoopsaNode for PublishedRoot {
    fn name(&self) -> &str {
        self.user.name()
    }

    fn item_names(&self) -> Vec<String> {
        merged(self.user.item_names(), self.extensions.item_names())
    }

    fn item(&self, name: &str) -> Option<Arc<dyn WoopsaNode>> {
        self.extensions.item(name).or_else(|| self.user.item(name))
    }

    fn property_names(&self) -> Vec<String> {
        self.user.property_names()
    }

    fn read_property(&self, name: &str) -> Result<WoopsaValue, WoopsaError> {
        self.user.read_property(name)
    }

    fn property_meta(&self, name: &str) -> Option<PropertyMeta> {
        self.user.property_meta(name)
    }

    fn write_property(&self, name: &str, value: WoopsaValue) -> Result<WoopsaValue, WoopsaError> {
        self.user.write_property(name, value)
    }

    fn method_names(&self) -> Vec<String> {
        merged(self.user.method_names(), self.extensions.method_names())
    }

    fn method_meta(&self, name: &str) -> Option<MethodMeta> {
        self.extensions
            .method_meta(name)
            .or_else(|| self.user.method_meta(name))
    }

    fn invoke_method(
        &self,
        name: &str,
        arguments: &HashMap<String, WoopsaValue>,
    ) -> Result<WoopsaValue, WoopsaError> {
        if self.extensions.method_meta(name).is_some() {
            self.extensions.invoke_method(name, arguments)
        } else {
            self.user.invoke_method(name, arguments)
        }
    }
}

/// Build server state and router around a user root object.
///
/// The published root shows the members of `user_root` plus the extensions:
/// the SubscriptionService object (subscriptions watch the user tree) and the
/// `MultiRequest` method, which resolves lazily against the published root
/// through a [`OnceLock`] because the root contains the method itself.
pub fn build_router(
    user_root: WoopsaObject,
    subscription_config: SubscriptionConfig,
    with_subscription: bool,
    with_multi_request: bool,
) -> (Arc<WoopsaServerState>, Router) {
    let user_tree: Arc<dyn WoopsaNode> = Arc::new(user_root);
    let mut extensions = WoopsaObject::root();

    let (engine, engine_object) =
        subscription::build(make_resolver(&user_tree), subscription_config);
    if with_subscription {
        extensions.add_item(Arc::new(engine_object));
    }

    let published_root: Arc<OnceLock<std::sync::Weak<dyn WoopsaNode>>> = Arc::new(OnceLock::new());
    if with_multi_request {
        multirequest::attach(&mut extensions, Arc::clone(&published_root));
    }

    let root_arc: Arc<dyn WoopsaNode> = Arc::new(PublishedRoot {
        user: user_tree,
        extensions,
    });
    let _ = published_root.set(Arc::downgrade(&root_arc));

    let state = Arc::new(WoopsaServerState {
        root: root_arc,
        subscription: engine,
        subscription_published: with_subscription,
    });
    let router = routes::router(Arc::clone(&state));
    (state, router)
}

/// Convenience: build the router and serve it on `addr` (async).
pub async fn serve(
    user_root: WoopsaObject,
    addr: std::net::SocketAddr,
) -> Result<(), Box<dyn std::error::Error>> {
    let (_state, router) = build_router(user_root, SubscriptionConfig::default(), true, true);
    let listener = tokio::net::TcpListener::bind(addr).await?;
    serve_http(listener, router).await?;
    Ok(())
}

/// Serve `router` over plain HTTP on `listener`.
///
/// Unlike `axum::serve` it closes connections on which no complete request
/// header arrives within 30 seconds, or whose client reads nothing for 60
/// seconds, so stalled clients cannot pile up. Speaks HTTP/1.1.
pub async fn serve_http(listener: tokio::net::TcpListener, router: Router) -> std::io::Result<()> {
    with_limits(axum_server::from_tcp(listener.into_std()?)?.acceptor(connection::Acceptor))
        .serve(router.into_make_service())
        .await
}

/// How long a client may take to send the header of its next request.
const HEADER_READ_TIMEOUT: Duration = Duration::from_secs(30);

fn with_limits<Address: axum_server::Address, Acceptor>(
    mut server: axum_server::Server<Address, Acceptor>,
) -> axum_server::Server<Address, Acceptor> {
    server
        .http_builder()
        .http1()
        .header_read_timeout(HEADER_READ_TIMEOUT);
    // With HTTP/2 a single connection could hold a hundred unread answers
    // without ever stalling, which `Connection` could not notice.
    server
        .http1_only()
        .first_request_timeout(HEADER_READ_TIMEOUT)
}
