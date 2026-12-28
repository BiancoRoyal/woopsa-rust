//! WOOPSA HTTP server (axum-based, feature `server`).
//!
//! Publishes a root [`crate::node::WoopsaNode`] under `/{prefix}{verb}/…` with
//! the four standard verbs, plus the MultiRequest root method and the
//! SubscriptionService object — matching the C# `WoopsaServer` route model.
//! Optional HTTP Basic authentication (feature-independent, see [`auth`]) and
//! TLS serving (feature `tls`).

pub mod auth;
pub mod multirequest;
pub mod resolver;
pub mod routes;
pub mod subscription;

use std::sync::{Arc, OnceLock};

use axum::Router;

use crate::node::WoopsaNode;
use crate::object::WoopsaObject;

pub use auth::AuthConfig;
pub use resolver::{Resolved, resolve};
pub use routes::WoopsaServerState;
pub use subscription::{
    SubscriptionConfig, SubscriptionService, build as build_subscription_service,
};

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

/// Build server state and router around a user root object.
///
/// Composition order (mirrors the C# server constructor):
/// 1. user items land in the root;
/// 2. the SubscriptionService object is added — its property resolver only ever
///    needs the **user** tree (subscriptions watch user properties; the service
///    itself exposes methods only), so it snapshots the user-only root;
/// 3. the `MultiRequest` method is attached, resolving lazily against the
///    finalized root through a [`OnceLock`] (the root references itself);
/// 4. the four verb routes are wired.
pub fn build_router(
    user_root: WoopsaObject,
    subscription_config: SubscriptionConfig,
    with_subscription: bool,
    with_multi_request: bool,
) -> (Arc<WoopsaServerState>, Router) {
    build_router_with_auth(
        user_root,
        subscription_config,
        with_subscription,
        with_multi_request,
        None,
    )
}

/// [`build_router`] plus optional HTTP Basic auth (see [`auth`]).
pub fn build_router_with_auth(
    user_root: WoopsaObject,
    subscription_config: SubscriptionConfig,
    with_subscription: bool,
    with_multi_request: bool,
    auth: Option<AuthConfig>,
) -> (Arc<WoopsaServerState>, Router) {
    // 1. user items into a fresh root
    let mut root = WoopsaObject::root();
    for name in user_root.item_names() {
        if let Some(item) = user_root.item(&name) {
            root.add_item(item);
        }
    }

    // 2. subscription engine + object; resolver sees the user-only tree
    let (engine, engine_object) = if with_subscription {
        let user_tree: Arc<dyn WoopsaNode> = Arc::new(user_root);
        let (svc, obj) = subscription::build(make_resolver(&user_tree), subscription_config);
        (Some(svc), Some(obj))
    } else {
        (None, None)
    };
    if let Some(obj) = engine_object {
        root.add_item(Arc::new(obj));
    }

    // 3. MultiRequest method with a lazy reference to the finalized root.
    //    The OnceLock is shared through an Arc so both the handler and this
    //    function keep access (the lock publishes the root once composed).
    let finalized_root: Arc<OnceLock<Arc<dyn WoopsaNode>>> = Arc::new(OnceLock::new());
    if with_multi_request {
        multirequest::attach(&mut root, Arc::clone(&finalized_root));
    }

    // 4. finalize: Arc the tree, publish it for MultiRequest, build the router
    let root_arc: Arc<dyn WoopsaNode> = Arc::new(root);
    let _ = finalized_root.set(Arc::clone(&root_arc));

    let engine = engine.unwrap_or_else(|| {
        let (svc, _obj) =
            subscription::build(make_resolver(&root_arc), SubscriptionConfig::default());
        svc
    });

    let state = Arc::new(WoopsaServerState {
        root: root_arc,
        subscription: engine,
    });
    let router = routes::router(Arc::clone(&state));

    // Optional Basic-auth layer wraps everything, like the C# authenticator
    // being attached to every route. Layers run outside-in: the middleware
    // (added last = outermost) must find the AuthConfig extension already in
    // the request, hence the Extension layer is registered first (inner).
    let router = match auth {
        Some(config) => router
            .layer(axum::middleware::from_fn(auth::basic_auth_middleware))
            .layer(axum::Extension(config)),
        None => router,
    };
    (state, router)
}

/// Convenience: build the router and serve it on `addr` (async).
pub async fn serve(
    user_root: WoopsaObject,
    addr: std::net::SocketAddr,
) -> Result<(), Box<dyn std::error::Error>> {
    let (_state, router) = build_router(user_root, SubscriptionConfig::default(), true, true);
    let listener = tokio::net::TcpListener::bind(addr).await?;
    axum::serve(listener, router).await?;
    Ok(())
}

/// TLS serving (feature `tls`): serve over HTTPS with the given PEM key/cert.
#[cfg(feature = "tls")]
pub async fn serve_tls(
    user_root: WoopsaObject,
    addr: std::net::SocketAddr,
    private_key_pem: &[u8],
    certificate_pem: &[u8],
    auth: Option<AuthConfig>,
) -> Result<(), Box<dyn std::error::Error>> {
    // rustls needs exactly one process-level CryptoProvider. Other crates in
    // the dependency graph (e.g. reqwest with native TLS features) may pull a
    // second provider, making the automatic choice ambiguous — install the
    // `ring` provider explicitly, once per process.
    install_tls_provider_once();

    let (_state, router) =
        build_router_with_auth(user_root, SubscriptionConfig::default(), true, true, auth);

    let key: Vec<u8> = {
        let mut reader = std::io::BufReader::new(private_key_pem);
        rustls_pemfile::private_key(&mut reader)?
            .ok_or("no private key found in PEM")?
            .secret_der()
            .to_vec()
    };
    let certs: Vec<Vec<u8>> = {
        let mut reader = std::io::BufReader::new(certificate_pem);
        rustls_pemfile::certs(&mut reader)
            .map(|c| c.map(|cert| cert.to_vec()))
            .collect::<Result<Vec<_>, _>>()?
    };

    let rustls_config = axum_server::tls_rustls::RustlsConfig::from_der(certs, key)
        .await
        .map_err(|e| format!("TLS config: {e}"))?;

    let handle = axum_server::Handle::new();
    axum_server::bind_rustls(addr, rustls_config)
        .handle(handle)
        .serve(router.into_make_service())
        .await?;
    Ok(())
}

/// Generate a self-signed certificate (feature `tls`) — key first, then cert.
/// Returns `(private_key_pem, certificate_pem)`; for throwaway deployments and
/// tests, not for production identity.
#[cfg(feature = "tls")]
pub fn generate_self_signed_cert(
    common_name: &str,
) -> Result<(Vec<u8>, Vec<u8>), Box<dyn std::error::Error>> {
    install_tls_provider_once();
    let cert = rcgen::generate_simple_self_signed(vec![common_name.to_string()])?;
    let key = cert.key_pair.serialize_pem().as_bytes().to_vec();
    let certificate = cert.cert.pem().as_bytes().to_vec();
    Ok((key, certificate))
}

/// Install the rustls CryptoProvider exactly once per process (idempotent).
/// We use `aws-lc-rs` (rustls' recommended provider): the `ring` provider is
/// deprecated for lacking post-quantum algorithm support, and pulling an
/// explicit default also disambiguates the process-wide choice when other
/// crates (reqwest & co.) register their own providers.
#[cfg(feature = "tls")]
fn install_tls_provider_once() {
    use std::sync::Once;
    static INSTALL: Once = Once::new();
    INSTALL.call_once(|| {
        let provider = rustls::crypto::aws_lc_rs::default_provider();
        let _ = provider.install_default();
    });
}
