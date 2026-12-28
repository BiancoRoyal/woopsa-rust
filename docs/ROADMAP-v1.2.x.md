# WOOPSA Rust — Roadmap v1.2.x

Versionierung und Planung sind an die **WOOPSA-Spezifikation v1.2.x** gebunden
(aktuell v1.2.1, 05.07.2022): eine `woopsa`-Crate-Version `1.2.x` bedeutet
*implementiert die Spec 1.2.x vollständig und konform* — bis inklusive aller
optionalen Bestandteile, die die Referenzimplementierungen bieten. Daran
schließen sich Komfort- und Ökosystem-Themen als 1.3+/2.0 an.

## Status heute (v0.2.0, Branch `feature/woopsa-v0.2`)

Abgedeckt: Kern-Protokoll (10 Werttypen, Pfad/Link, Fehler mit HTTP-Mapping,
JSON-Envelopes wire-kompatibel zur C#-Referenz), alle 4 Verbs über HTTP,
MultiRequest, SubscriptionService (mit Initialwert-Benachrichtigung,
Overflow-Acknowledge, Channel-Lifetime), asynchroner Client, CI
(Linux/macOS/Windows + MSRV 1.85), 42 Tests, clippy-strict, Doctests.

## M1 (v0.3) — Konformanz abschließen

Ziel: jeden Norm-Satz der Spec v1.2.1 erfüllen bzw. durch Tests belegen.

- **Spez-Konformitäts-Suite**: systematische Testabdeckung je Spez-Abschnitt
  (Value-Typen, Verbs, Errors, Extensions) mit Spec-Zitaten als Testnamen
  (`tests/conformance/spec_v1_2_1.rs`).
- **CTT (Compliance Test Tool)**: ausführbares Cargo-Tool `woopsa-ctt`, das
  beliebige WOOPSA-Server prüft (Vollständigkeit der Verbs, Error-Codes
  404/400/500, Envelope-Formen, MultiRequest-/Subscription-Roundtrips).
- **Interop-Harness**: C#-DemoServer (dotnet) und JS-Node-Server als Fixtures,
  gegen die der Rust-Client läuft; umgekehrt prüft das CTT den Rust-Server.
- **Interop-Korrektheit offener Punkte**: negative TimeSpan (Spec erlaubt
  negative Sekunden — `as_duration` lehnt sie derzeit ab; zusätzlich als
  f64-Pfad testen), JS-Referenz-Defaults (Monitor 0.02 s / Publish 0.05 s) als
  Client-Defaults übernehmen.
- **Link-Handling**: `ResourceUrl`-Roundtrip-Tests; WoopsaLink-Dekodierung an
  der Servergrenze.

Release-Kriterium: jeder Spec-Abschnitt ist durch die Conformance-Suite
abgedeckt.

## M2 (v0.4) — Authentifizierung und Transport-Härte

- **HTTP Basic Auth** (C#-`WWWAuthenticator`-Modell): axum-Middleware, Client
  mit Benutzer/Passwort, 401 + `WWW-Authenticate: Basic realm="…"`.
- **TLS**: Doku + Beispiel für TLS-Terminierung (axum-rustls) und
  Reverse-Proxy-Betrieb; Client mit rustls für https-URLs.
- **Timeouts/Resilienz**: konfigurierbare Request-Timeouts am Client,
  Reconnect-Logik nach `WoopsaInvalidSubscriptionChannelException` beim
  WaitNotification-Langpolling.

Release-Kriterium: Basic-Auth-Interop mit dem C#-Demo-Server getestet.

## M3 (v0.5) — Ergonomie und Ökosystem

- **`woopsa-derive`** Proc-Macro: `#[derive(WoopsaExpose)]` auf eigenen
  Structs generiert die `WoopsaNode`-Implementierung — der endgültige
  Reflection-Ersatz.
- **Blocking-Client** (Feature `blocking`): dieselbe API synchron für
  CLI-/Embedded-Nutzer ohne Runtime.
- **Subscription-Comfort-API**: `client.subscribe(path, |value| …)` mit
  Auto-Reconnect und Backpressure-Handling.
- **Client-Defaults** analog JS-Referenz, konfigurierbar.

Release-Kriterium: das WeatherStation-Example läuft per derive-Macro ohne
manuelle Builder.

## M4 (v1.0) — Produktionsreife

- Last-/Soaking-Tests (große Bäume, viele Subscriptions, lange Laufzeiten).
- Strukturierte `tracing`-Integration (feature-gated).
- Criterion-Benchmarks für Resolver und Envelope-Serialisierung; Leistungsbudget
  im CI (keine >10 %-Regression).
- Semver-stabile Public-API, API-Review, Dokumentationspolitur (docs.rs mit
  Beispielen je Public-Item).

`1.0` = Spec 1.2.1 vollständig implementiert + produktionsgetestet.

## M5 (v1.2.0) — „Spec-Deckungsgleichheit"

- **Formale Selbstauskunft** über Spec-Konformanz: jede optionale Erweiterung
  implementiert (SubscriptionService **und** MultiRequest, Betrieb mit und ohne
  Auth); `docs/COMPATIBILITY.md` mapt jedes Spec-Kapitel auf Crate-Module und
  Tests.
- **Interop-Zertifikat**: CTT läuft grün gegen C#- und JS-Referenzserver in CI.

## M6 (v1.2.1) — Wartungsmodus

- Tracking eventueller Spez-Änderungen im WOOPSA-Projekt; letzte Spec-Revision
  dauerhaft als `docs/SPEC-SNAPSHOT.md` archiviert.
- Nur Bugfixes; neue Features gehen in 1.3+/2.0 (WebSocket-Endpunkt für
  Subscriptions, Discovery/Caching, OPC-UA-Bridge-Überlegungen).

## Bewusst nicht in v1.2.x

WebSocket-Transport, OPC-UA-Bridge, `meta`-Caching/Discovery — die Spec 1.2.x
fordert nichts davon; Themen für 1.3+/2.0.
