# WOOPSA Rust — Roadmap v1.2.x

Die Version folgt der **WOOPSA-Spezifikation v1.2.x** (aktuell v1.2.1,
05.07.2022): Eine `woopsa`-Version `1.2.x` setzt die Spezifikation 1.2.x
vollständig um, mit beiden Erweiterungen und mit oder ohne Anmeldung. Nach 0.3.0
kommt deshalb direkt 1.2.1, ohne Zwischenversionen.

## 1.2.1

| Teil | Beleg |
|---|---|
| Jede normative Aussage der Spezifikation | Matrix in `COMPATIBILITY.md`, `tests/conformance/spec_v1_2_1.rs` |
| Datenaustausch mit den Originalen in C# und JavaScript | `interop/run.sh`, `woopsa-ctt`, beide in der CI |
| HTTP Basic Auth und TLS | `tests/auth.rs`, `tests/tls.rs`, `interop/run.sh` |
| Abos überstehen Abbrüche und Neustarts, Lücken werden gemeldet | `tests/reconnect.rs`, `tests/hardening.rs` |
| Maschinen wie in OPC UA for Machinery (Feature `machinery`) | `tests/machinery.rs`, `interop/machinery.sh` gegen einen echten OPC-UA-Server |
| Beschädigte Anfragen | `tests/malformed_input.rs` |
| Feindliche Clients, Server und Gateways, Anhalten, defekte Sensoren | `tests/resilience.rs` |
| Aufträge verschiedenster Struktur | `examples/woodworking`, in `interop/machinery.sh` auch gegen einen echten OPC-UA-Server |
| Speicher, Tasks und CPU wachsen nicht an | `tests/soak.rs`; in der CI eine Minute für Speicher und Tasks, die CPU erst ab 10 Minuten, also im Lauf vor der Freigabe |
| Stabile öffentliche API | Durchsicht, Änderungen in `CHANGELOG.md` |

Offen ist nur die Freigabe.

## 1.3 und später

Nichts davon verlangt die Spezifikation 1.2.1:

- `woopsa-derive`: `#[derive(WoopsaExpose)]` erzeugt die `WoopsaNode`-Umsetzung
- Client ohne async-Laufzeit, Abos mit Rückruffunktion
- `tracing`, Benchmarks mit Leistungsbudget in der CI
- WebSocket-Transport, Zwischenspeichern von `meta`, Auffinden von Servern
- eine OPC-UA-Bridge als Produkt; die vorhandene in `interop/opcua-bridge` ist
  ein Prüfmittel ohne Verschlüsselung und wird nicht veröffentlicht
