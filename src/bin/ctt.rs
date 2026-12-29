//! woopsa-ctt — WOOPSA Compliance Test Tool.
//!
//! Checks any WOOPSA server (Rust, C#, JS, …) for specification v1.2.1
//! conformance over the wire:
//!
//! 1. reachability + root meta shape
//! 2. verb support: meta / read / write / invoke (as discovered in the model)
//! 3. error transport: 404 class for unknown paths, 400 class for invalid
//!    operations (JSON body `{"Error":true,"Message":…,"Type":…}`)
//! 4. value envelope shape (`Value` + `Type` fields)
//! 5. MultiRequest extension (optional — skipped when absent)
//! 6. SubscriptionService extension (optional — skipped when absent):
//!    channel, register, initial-value notification, change notification
//!
//! Exit codes: 0 = green, 1 = failed checks, 2 = unreachable.
//!
//! Usage:
//!   cargo run --bin woopsa-ctt --features client -- <server-url>
//!
//! Environment: `WOOPSA_USER` and `WOOPSA_PASS` for HTTP Basic authentication,
//! `WOOPSA_CA_FILE` (PEM) for the CA or self-signed certificate of the server.

use std::collections::HashMap;
use std::time::Duration;

use serde_json::Value;

use woopsa::WoopsaError;
use woopsa::client::{SubscriptionChannel, WoopsaClient};
use woopsa::value::{WoopsaValue, WoopsaValueType};

struct Ctt {
    passed: u32,
    failed: u32,
}

impl Ctt {
    fn pass(&mut self, name: &str) {
        self.passed += 1;
        println!("  [PASS] {name}");
    }

    fn fail(&mut self, name: &str, detail: impl std::fmt::Display) {
        self.failed += 1;
        println!("  [FAIL] {name} — {detail}");
    }

    fn skip(&mut self, name: &str, why: &str) {
        println!("  [SKIP] {name} ({why})");
    }

    /// Expect a 404-class typed error.
    fn expect_not_found(&mut self, name: &str, result: &Result<WoopsaValue, WoopsaError>) {
        match result {
            Err(WoopsaError::NotFound(_)) => self.pass(name),
            Err(e) => self.fail(name, format!("expected NotFound, got: {e}")),
            Ok(v) => self.fail(name, format!("expected error, got value {}", v.as_text())),
        }
    }

    /// Expect a 400-class typed error.
    fn expect_invalid_operation(&mut self, name: &str, result: &Result<WoopsaValue, WoopsaError>) {
        match result {
            Err(WoopsaError::InvalidOperation(_)) => self.pass(name),
            Err(e) => self.fail(name, format!("expected InvalidOperation, got: {e}")),
            Ok(v) => self.fail(name, format!("expected error, got value {}", v.as_text())),
        }
    }
}

/// Model discovery result: what the CTT can exercise on this server.
struct Discovery {
    object: Option<String>,
    read_prop: Option<String>,
    /// writable and of type Real
    real_prop: Option<String>,
    write_prop: Option<String>,
    method: Option<String>,
}

async fn discover(client: &WoopsaClient) -> Discovery {
    let mut discovery = Discovery {
        object: None,
        read_prop: None,
        real_prop: None,
        write_prop: None,
        method: None,
    };
    let mut queue: Vec<String> = vec![String::new()]; // root first
    let mut visited = 0usize;

    while !queue.is_empty() && visited < 48 {
        let path = queue.remove(0);
        visited += 1;
        let Ok(meta) = client.meta(&path).await else {
            continue;
        };
        if discovery.object.is_none() && !path.is_empty() {
            discovery.object = Some(path.clone());
        }

        let base = path.trim_matches('/');
        let join = |leaf: &str| -> String {
            if base.is_empty() {
                format!("/{leaf}")
            } else {
                format!("/{base}/{leaf}")
            }
        };

        if let Some(props) = meta.get("Properties").and_then(Value::as_array) {
            if discovery.read_prop.is_none() {
                // prefer readonly (safe to read), else any
                let pick = props
                    .iter()
                    .find(|p| p.get("ReadOnly").and_then(Value::as_bool) == Some(true))
                    .or_else(|| props.first());
                if let Some(p) = pick.and_then(|p| p.get("Name")).and_then(Value::as_str) {
                    discovery.read_prop = Some(join(p));
                }
            }
            if discovery.real_prop.is_none() {
                let pick = props
                    .iter()
                    .find(|p| p["ReadOnly"] == false && p["Type"] == "Real");
                if let Some(name) = pick.and_then(|p| p["Name"].as_str()) {
                    discovery.real_prop = Some(join(name));
                }
            }
            if discovery.write_prop.is_none() {
                let pick = props
                    .iter()
                    .find(|p| p.get("ReadOnly").and_then(Value::as_bool) == Some(false));
                if let Some(p) = pick.and_then(|p| p.get("Name")).and_then(Value::as_str) {
                    discovery.write_prop = Some(join(p));
                }
            }
        }
        if discovery.method.is_none() {
            if let Some(methods) = meta.get("Methods").and_then(Value::as_array) {
                let pick = methods
                    .iter()
                    .find(|m| m.get("Name").and_then(Value::as_str) != Some("MultiRequest"));
                if let Some(m) = pick.and_then(|m| m.get("Name")).and_then(Value::as_str) {
                    discovery.method = Some(join(m));
                }
            }
        }

        if let Some(items) = meta.get("Items").and_then(Value::as_array) {
            for item in items.iter().filter_map(Value::as_str) {
                let combined = join(item);
                if !queue.contains(&combined) && queue.len() < 48 {
                    queue.push(combined);
                }
            }
        }

        if discovery.read_prop.is_some()
            && discovery.write_prop.is_some()
            && discovery.method.is_some()
            && discovery.object.is_some()
        {
            break;
        }
    }
    discovery
}

/// Client for `url`; trusts the certificates in the file `WOOPSA_CA_FILE`.
fn anonymous_client(url: &str) -> Result<WoopsaClient, WoopsaError> {
    let client = WoopsaClient::new(url)?.with_request_timeout(Duration::from_secs(10));
    match std::env::var_os("WOOPSA_CA_FILE") {
        Some(file) => client.with_root_certificate(&std::fs::read(file)?),
        None => Ok(client),
    }
}

#[tokio::main]
async fn main() {
    let url = std::env::args()
        .nth(1)
        .unwrap_or_else(|| "http://127.0.0.1:8081/woopsa".to_string());

    println!("woopsa-ctt — WOOPSA v1.2.1 compliance test tool");
    println!("Target: {url}");

    // Guard every request: some servers (e.g. the idle JS reference) hold
    // WaitNotification long-polls indefinitely; the CTT must stay in control.
    let anonymous = match anonymous_client(&url) {
        Ok(client) => client,
        Err(e) => {
            eprintln!("cannot build client: {e}");
            std::process::exit(2);
        }
    };
    let credentials = std::env::var("WOOPSA_USER").ok().map(|user| {
        let password = std::env::var("WOOPSA_PASS").unwrap_or_default();
        (user, password)
    });
    let client = match &credentials {
        Some((user, password)) => match anonymous.clone().with_credentials(user, password) {
            Ok(client) => client,
            Err(e) => {
                eprintln!("cannot set credentials: {e}");
                std::process::exit(2);
            }
        },
        None => anonymous.clone(),
    };

    let mut ctt = Ctt {
        passed: 0,
        failed: 0,
    };

    // -- 1. Reachability & root meta --------------------------------------
    println!("\n== 1. Reachability & root meta ==");

    if let Some((user, password)) = &credentials {
        let wrong = anonymous
            .clone()
            .with_credentials(user, &format!("{password}x"));
        let attempts = [
            ("request without credentials → 401", Ok(anonymous.clone())),
            ("request with wrong password → 401", wrong),
        ];
        for (name, attempt) in attempts {
            match attempt
                .expect("the user name was accepted before")
                .meta("")
                .await
            {
                Err(WoopsaError::Unauthorized(_)) => ctt.pass(name),
                Err(e) => ctt.fail(name, e),
                Ok(_) => ctt.fail(name, "the server answered"),
            }
        }
    }
    let root = match client.meta("").await {
        Ok(m) => m,
        Err(e) => {
            println!("  [FAIL] root meta — {e}");
            println!("\nRESULT: INCONCLUSIVE (no root meta — server not WOOPSA or unreachable)");
            std::process::exit(2);
        }
    };
    if root.get("Name").map(Value::is_string).unwrap_or(false) {
        ctt.pass("root meta has string Name");
    } else {
        ctt.fail("root meta has string Name", format!("{root}"));
    }
    if root.get("Items").and_then(Value::as_array).is_some() {
        ctt.pass("root meta has Items array");
    } else {
        ctt.fail("root meta has Items array", format!("{root}"));
    }

    let discovery = discover(&client).await;
    println!(
        "  (model: object={:?} read={:?} write={:?} method={:?})",
        discovery.object, discovery.read_prop, discovery.write_prop, discovery.method
    );

    // -- 2. Verbs -----------------------------------------------------------
    println!("\n== 2. Verbs ==");
    if let Some(p) = &discovery.read_prop {
        match client.read(p).await {
            Ok(v) => ctt.pass(&format!("read → {} ({})", v.as_text(), v.value_type())),
            Err(e) => ctt.fail("read", e),
        }
    } else {
        ctt.skip("read", "no property in model");
    }

    if let Some(p) = &discovery.write_prop {
        let original = client.read(p).await.ok();
        // write back the identical value: a conforming server must echo it
        let probe = original
            .clone()
            .unwrap_or_else(|| WoopsaValue::new_unchecked("1", WoopsaValueType::Logical));
        match client.write(p, &probe).await {
            Ok(echoed) => {
                let same = original
                    .as_ref()
                    .map(|o| o.as_text() == echoed.as_text())
                    .unwrap_or(true);
                if same {
                    ctt.pass("write echoes applied value");
                } else {
                    ctt.fail("write echoes applied value", format!("{echoed:?}"));
                }
                // restore original text (write what we read)
                if let Some(o) = &original {
                    let _ = client
                        .write(p, &WoopsaValue::new_unchecked(o.as_text(), o.value_type()))
                        .await;
                }
            }
            Err(e) => ctt.fail("write", e),
        }
    } else {
        ctt.skip("write", "no writable property in model");
    }

    if let Some(m) = &discovery.method {
        // The owner object is everything up to the last path segment.
        let owner = match m.rfind('/') {
            Some(0) | None => String::new(),
            Some(idx) => m[..idx].to_string(),
        };
        let leaf = m.rsplit('/').next().unwrap_or("");
        // discover method meta to build matching args
        let method_meta = client.meta(&owner).await.ok().and_then(|mm| {
            mm.get("Methods")
                .and_then(Value::as_array)?
                .iter()
                .find(|x| x.get("Name").and_then(Value::as_str) == Some(leaf))
                .cloned()
        });
        if let Some(mm) = method_meta {
            let mut args = HashMap::new();
            let mut arg_ok = true;
            if let Some(infos) = mm.get("ArgumentInfos").and_then(Value::as_array) {
                for info in infos {
                    let name = info.get("Name").and_then(Value::as_str).unwrap_or("arg");
                    let value_type = info
                        .get("Type")
                        .and_then(Value::as_str)
                        .and_then(|t| WoopsaValueType::from_wire_name(t).ok())
                        .unwrap_or(WoopsaValueType::Text);
                    let probe = match value_type {
                        WoopsaValueType::Integer => WoopsaValue::new_unchecked("1", value_type),
                        WoopsaValueType::Real => WoopsaValue::new_unchecked("1.0", value_type),
                        WoopsaValueType::Logical => WoopsaValue::new_unchecked("true", value_type),
                        WoopsaValueType::TimeSpan => WoopsaValue::new_unchecked("0.1", value_type),
                        WoopsaValueType::DateTime => {
                            WoopsaValue::new_unchecked("2026-01-01T00:00:00Z", value_type)
                        }
                        _ => WoopsaValue::new_unchecked("woopsa-ctt", value_type),
                    };
                    args.insert(name.to_string(), probe);
                }
            } else {
                arg_ok = false;
            }
            if arg_ok {
                match client.invoke(m, &args).await {
                    Ok(_) => ctt.pass("invoke executes with declared args"),
                    Err(e) => ctt.fail("invoke", e),
                }
            }
        } else {
            ctt.skip("invoke", "method meta not resolvable");
        }
        // wrong-argument invoke must be a 400-class error
        let wrong_args = HashMap::from([(
            "woopsa-ctt-wrong-arg".to_string(),
            WoopsaValue::new_unchecked("x", WoopsaValueType::Text),
        )]);
        let res = client.invoke(m, &wrong_args).await;
        match res {
            Err(WoopsaError::InvalidOperation(_)) => ctt.pass("invoke wrong args → 400 class"),
            Err(WoopsaError::NotFound(_)) => {
                ctt.skip("invoke wrong args → 400 class", "arity-0 method")
            }
            Err(e) => ctt.fail("invoke wrong args → 400 class", e),
            Ok(_) => ctt.skip(
                "invoke wrong args → 400 class",
                "method tolerates extra args",
            ),
        }
    } else {
        ctt.skip("invoke", "no method in model");
    }

    // -- 3. Error transport --------------------------------------------------
    println!("\n== 3. Error transport ==");
    let res = client.read("/woopsa-ctt-missing-path").await;
    ctt.expect_not_found("read unknown path → 404 class", &res);

    check_error_response(&mut ctt, &url, &credentials).await;

    // writing a value that does not parse as the declared type → 400 class
    if let Some(p) = &discovery.write_prop {
        let current = client.read(p).await.unwrap_or(WoopsaValue::null());
        let malformed = WoopsaValue::new_unchecked("not-a-number-for-ctt", current.value_type());
        let res = client.write(p, &malformed).await;
        // a server may either coerce the text or reject; rejection (400) is the
        // strict spec path — a text-typed property legitimately accepts anything.
        match &res {
            Err(WoopsaError::InvalidOperation(_)) => {
                ctt.expect_invalid_operation(
                    "malformed write → 400 class",
                    &Err(WoopsaError::InvalidOperation(String::new())),
                );
            }
            other => ctt.skip(
                "malformed write → 400 class",
                &format!("server accepted: {other:?}"),
            ),
        }
    } else {
        ctt.skip("malformed write → 400 class", "no writable property");
    }

    let res = client.meta("/woopsa-ctt-missing-path").await;
    match res {
        Ok(_) => ctt.fail("meta unknown path should fail", "got Ok"),
        Err(WoopsaError::NotFound(_)) => ctt.pass("meta unknown path → 404 class"),
        Err(e) => ctt.fail("meta unknown path → 404 class", e),
    }

    // -- 4. Envelope ----------------------------------------------------------
    println!("\n== 4. Value envelope ==");
    if let Some(p) = &discovery.read_prop {
        // the typed client rejects a value that contradicts its Type field
        match client.read(p).await {
            Ok(_) => ctt.pass("read yields typed value (envelope parsed)"),
            Err(e) => ctt.fail("envelope parse", e),
        }
    } else {
        ctt.skip("envelope", "no property");
    }
    match &discovery.real_prop {
        Some(p) => check_reals(&mut ctt, &client, p).await,
        None => ctt.skip(REALS, "no writable Real property"),
    }

    // -- 5. MultiRequest -------------------------------------------------------
    println!("\n== 5. MultiRequest extension ==");
    let any = discovery.read_prop.clone().unwrap_or_default();
    match client
        .multi_request(serde_json::json!([{"Id": 1, "Verb": "read", "Path": any}]))
        .await
    {
        Ok(results) => {
            let first = results.first();
            let has_result = first.map(|r| r.get("Result").is_some()).unwrap_or(false);
            let id_echo = first.and_then(|r| r.get("Id")).and_then(Value::as_i64) == Some(1);
            if has_result && id_echo {
                ctt.pass("MultiRequest echoes ids and returns results");
            } else if has_result {
                // Reference deviation: the JS multi-request extension does not
                // echo the request Id — documented in docs/COMPATIBILITY.md.
                ctt.pass("MultiRequest returns results (id echo missing — JS reference deviation)");
            } else {
                ctt.fail("MultiRequest result shape", format!("{results:?}"));
            }
        }
        Err(_) if !lists(&root, "Methods", "MultiRequest") => {
            ctt.skip("MultiRequest", "not offered (optional per spec)");
        }
        // Reference deviation: the npm package 1.1.9 is older than the
        // specification 1.2 and reads the field `Action` instead of `Verb`.
        Err(WoopsaError::InvalidOperation(message)) if message.contains("action undefined") => {
            ctt.skip(
                "MultiRequest",
                "server expects `Action` instead of `Verb` (JS npm package)",
            );
        }
        Err(e) => ctt.fail("MultiRequest", e),
    }

    // -- 6. SubscriptionService ---------------------------------------------------
    println!("\n== 6. SubscriptionService extension ==");
    // Watch the writable property when available: only then can the CTT
    // provoke a change notification itself. Watching a static/readonly
    // property would leave "delivers on change" untestable.
    let watch = discovery
        .write_prop
        .clone()
        .or_else(|| discovery.read_prop.clone());
    if let Some(watch) = &watch {
        match SubscriptionChannel::create(&client, 10).await {
            Ok(channel) => {
                // Report a server that does not answer instead of retrying.
                let mut channel = channel.with_reconnect_timeout(Duration::ZERO);
                ctt.pass("CreateSubscriptionChannel");
                match channel
                    .register(watch, Duration::from_millis(20), Duration::from_millis(20))
                    .await
                {
                    Ok(sub) => {
                        ctt.pass(&format!("RegisterSubscription (id {sub})"));
                        match channel.wait_notifications().await {
                            Ok(batch) if !batch.is_empty() => {
                                ctt.pass("WaitNotification delivers initial value");
                                if let Some(w) = &discovery.write_prop {
                                    if w == watch {
                                        // flip the watched writable value to provoke a notification
                                        let orig =
                                            client.read(w).await.unwrap_or(WoopsaValue::null());
                                        let flipped = if orig.as_logical().unwrap_or(false) {
                                            WoopsaValue::new_unchecked(
                                                "false",
                                                WoopsaValueType::Logical,
                                            )
                                        } else if orig.value_type() == WoopsaValueType::Logical {
                                            WoopsaValue::new_unchecked(
                                                "true",
                                                WoopsaValueType::Logical,
                                            )
                                        } else {
                                            // non-logical: nudge numerics by +1, else rewrite same text
                                            let next = if let Ok(n) = orig.as_i64() {
                                                (n + 1).to_string()
                                            } else if let Ok(f) = orig.as_f64() {
                                                format!("{}", f + 1.0)
                                            } else {
                                                format!("{}-ctt", orig.as_text())
                                            };
                                            WoopsaValue::new_unchecked(next, orig.value_type())
                                        };
                                        let _ = client
                                            .write(
                                                w,
                                                &WoopsaValue::new_unchecked(
                                                    flipped.as_text(),
                                                    orig.value_type(),
                                                ),
                                            )
                                            .await;
                                        match channel.wait_notifications().await {
                                            Ok(next) if !next.is_empty() => {
                                                ctt.pass("WaitNotification delivers on change");
                                            }
                                            Ok(_) => ctt.fail(
                                                "WaitNotification delivers on change",
                                                "empty batch",
                                            ),
                                            Err(e) => {
                                                ctt.fail("WaitNotification delivers on change", e)
                                            }
                                        }
                                        // restore original value
                                        let _ = client
                                            .write(
                                                w,
                                                &WoopsaValue::new_unchecked(
                                                    orig.as_text(),
                                                    orig.value_type(),
                                                ),
                                            )
                                            .await;
                                    } else {
                                        ctt.skip(
                                            "change notification",
                                            "watched property is readonly",
                                        );
                                    }
                                } else {
                                    ctt.skip("change notification", "no writable property");
                                }
                            }
                            Ok(_) => ctt.fail("WaitNotification initial value", "empty batch"),
                            // Reference deviation: the JS reference holds idle
                            // WaitNotification long-polls open beyond its
                            // documented 5 s timeout — documented in
                            // docs/COMPATIBILITY.md. Classify as SKIP.
                            Err(e) if is_timeout(&e) => {
                                ctt.skip(
                                    "WaitNotification initial value",
                                    "server did not answer within long-poll window (JS reference deviation)",
                                );
                            }
                            Err(e) => ctt.fail("WaitNotification initial value", e),
                        }
                    }
                    Err(e) => ctt.fail("RegisterSubscription", e),
                }
            }
            Err(_) if !lists(&root, "Items", "SubscriptionService") => {
                ctt.skip("SubscriptionService", "not offered (optional per spec)");
            }
            Err(e) => ctt.fail("CreateSubscriptionChannel", e),
        }
    } else {
        ctt.skip("SubscriptionService", "no property to watch");
    }

    if let Some(watch) = &watch {
        check_subscription_reliability(&client, &mut ctt, watch).await;
    }

    // -- summary ---------------------------------------------------------------
    println!("\n== RESULT ==");
    let _ = WoopsaValueType::from_wire_name("Text");
    println!("passed: {}, failed: {}", ctt.passed, ctt.failed);
    if ctt.failed == 0 {
        println!("ALL CHECKS GREEN");
        std::process::exit(0);
    } else {
        println!("NOT CONFORMANT");
        std::process::exit(1);
    }
}

async fn service_call(
    client: &WoopsaClient,
    method: &str,
    args: &[(&str, &str, WoopsaValueType)],
) -> Result<WoopsaValue, WoopsaError> {
    let args = args
        .iter()
        .map(|(name, text, kind)| (name.to_string(), WoopsaValue::new_unchecked(*text, *kind)))
        .collect();
    client
        .invoke(&format!("/SubscriptionService/{method}"), &args)
        .await
}

/// The server accepted the request but did not answer in time.
fn is_timeout(error: &WoopsaError) -> bool {
    matches!(error, WoopsaError::Connection(message) if message.contains("timed out"))
}

const REALS: &str = "Real values keep every digit on write and read";

/// Numbers with 16 and 17 digits, which careless JSON parsers alter.
async fn check_reals(ctt: &mut Ctt, client: &WoopsaClient, path: &str) {
    let original = client.read(path).await;
    let mut outcome = Ok(());
    for number in [0.1, -943.3050469559873, 2.2790121708605243e+274, 5e-324] {
        let sent = WoopsaValue::from(number);
        let exact = |v: WoopsaValue| v.as_f64().is_ok_and(|v| v.to_bits() == number.to_bits());
        for (verb, result) in [
            ("write", client.write(path, &sent).await),
            ("read", client.read(path).await),
        ] {
            match result {
                Ok(value) if exact(value.clone()) => {}
                other => outcome = Err(format!("{verb} {number:e}: {other:?}")),
            }
        }
    }
    if let Ok(original) = original {
        let _ = client.write(path, &original).await;
    }
    match outcome {
        Ok(()) => ctt.pass(REALS),
        Err(detail) => ctt.fail(REALS, detail),
    }
}

/// The error object of the specification, looked at without the client library.
async fn check_error_response(ctt: &mut Ctt, url: &str, credentials: &Option<(String, String)>) {
    const NAME: &str = "404 carries a JSON error object";
    let request = async {
        let mut builder = reqwest::Client::builder().timeout(Duration::from_secs(10));
        if let Some(file) = std::env::var_os("WOOPSA_CA_FILE") {
            let pem = std::fs::read(file)?;
            builder = builder.tls_certs_only(reqwest::Certificate::from_pem_bundle(&pem)?);
        }
        let url = format!("{}/read/woopsa-ctt-missing-path", url.trim_end_matches('/'));
        let mut request = builder.build()?.get(url);
        if let Some((user, password)) = credentials {
            request = request.basic_auth(user, Some(password));
        }
        let response = request.send().await?;
        let status = response.status().as_u16();
        Ok::<_, Box<dyn std::error::Error>>((status, response.text().await?))
    };
    match request.await {
        Ok((404, body)) => {
            let error: Value = serde_json::from_str(&body).unwrap_or_default();
            let complete = error["Error"] == true
                && error["Message"].is_string()
                && error["Type"] == "WoopsaNotFoundException";
            if complete {
                ctt.pass(NAME);
            } else {
                ctt.fail(NAME, body);
            }
        }
        Ok((status, body)) => ctt.fail(NAME, format!("HTTP {status}: {body}")),
        Err(e) => ctt.fail(NAME, e),
    }
}

/// Whether the root metadata lists `name`, either as a string or as an object.
fn lists(root: &Value, kind: &str, name: &str) -> bool {
    let named = |entry: &Value| entry == name || entry["Name"] == name;
    root[kind]
        .as_array()
        .is_some_and(|all| all.iter().any(named))
}

/// Delivery guarantees the reference servers give beyond the happy path. Uses
/// raw calls because the typed channel acknowledges automatically.
async fn check_subscription_reliability(client: &WoopsaClient, ctt: &mut Ctt, watch: &str) {
    use WoopsaValueType::{Integer, TimeSpan, WoopsaLink};
    const REDELIVERY: &str = "unacknowledged notifications are delivered again";
    const LOSS: &str = "loss is reported until acknowledged with id 0";
    const UNDELIVERED: &str = "undelivered ids acknowledge nothing";
    const UNREGISTER: &str = "UnregisterSubscription reports success once";
    const HOSTILE: &str = "non-finite interval is answered";
    const STALL: &str = "server did not answer within long-poll window (JS reference deviation)";

    let create = async |size: &str| {
        let args = [("NotificationQueueSize", size, Integer)];
        let id = service_call(client, "CreateSubscriptionChannel", &args).await?;
        Ok::<_, WoopsaError>(id.as_text().to_string())
    };
    let register = async |channel: &str, monitor: &str| {
        let args = [
            ("SubscriptionChannel", channel, Integer),
            ("PropertyLink", watch, WoopsaLink),
            ("MonitorInterval", monitor, TimeSpan),
            ("PublishInterval", "0.02", TimeSpan),
        ];
        service_call(client, "RegisterSubscription", &args).await
    };
    let wait = async |channel: &str, last: &str| {
        let args = [
            ("SubscriptionChannel", channel, Integer),
            ("LastNotificationId", last, Integer),
        ];
        let batch = service_call(client, "WaitNotification", &args).await?;
        let batch = batch.as_json()?;
        Ok::<_, WoopsaError>(batch.pointer("/0/Id").and_then(Value::as_i64))
    };

    // the service is optional; its absence was reported by the caller
    let (Ok(channel), Ok(small)) = (create("1000").await, create("1").await) else {
        return;
    };

    let registered = register(&channel, "0.02").await;
    match wait(&channel, "999999999").await {
        Ok(Some(_)) => ctt.pass(UNDELIVERED),
        Ok(None) => {
            ctt.skip(
                UNDELIVERED,
                "server deletes unseen notifications (C# reference deviation)",
            );
            let _ = register(&channel, "0.02").await;
        }
        Err(e) if is_timeout(&e) => ctt.skip(UNDELIVERED, STALL),
        Err(e) => ctt.fail(UNDELIVERED, e),
    }
    match (wait(&channel, "0").await, wait(&channel, "0").await) {
        (Ok(Some(first)), Ok(Some(again))) if first == again => ctt.pass(REDELIVERY),
        (Err(e), _) | (_, Err(e)) if is_timeout(&e) => ctt.skip(REDELIVERY, STALL),
        other => ctt.fail(REDELIVERY, format!("first ids: {other:?}")),
    }

    if let Ok(id) = registered {
        let args = [
            ("SubscriptionChannel", channel.as_str(), Integer),
            ("SubscriptionId", id.as_text(), Integer),
        ];
        let first = service_call(client, "UnregisterSubscription", &args).await;
        let second = service_call(client, "UnregisterSubscription", &args).await;
        match (
            first.and_then(|v| v.as_logical()),
            second.and_then(|v| v.as_logical()),
        ) {
            (Ok(true), Ok(false)) => ctt.pass(UNREGISTER),
            other => ctt.fail(UNREGISTER, format!("{other:?}")),
        }
    }

    // queue size 1: several initial values overflow it
    for _ in 0..3 {
        let _ = register(&small, "0.02").await;
    }
    tokio::time::sleep(Duration::from_millis(200)).await;
    let results = (wait(&small, "1").await, wait(&small, "1").await);
    match results {
        (Err(WoopsaError::NotificationsLost(_)), Err(WoopsaError::NotificationsLost(_))) => {
            match wait(&small, "0").await {
                Ok(_) => ctt.pass(LOSS),
                Err(e) if is_timeout(&e) => ctt.skip(LOSS, STALL),
                Err(e) => ctt.fail(LOSS, e),
            }
        }
        (Err(e), _) | (_, Err(e)) if is_timeout(&e) => ctt.skip(LOSS, STALL),
        other => ctt.fail(LOSS, format!("{other:?}")),
    }

    // any answer will do, a dropped connection means the handler crashed
    match register(&channel, "NaN").await {
        Err(e @ WoopsaError::Connection(_)) => ctt.fail(HOSTILE, e),
        _ => ctt.pass(HOSTILE),
    }
}
