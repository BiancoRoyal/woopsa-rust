# WOOPSA Compatibility Matrix

Wire behaviour of the `woopsa` Rust crate compared against the two official
reference implementations, as verified by `woopsa-ctt` and manual probing
(2026-12-28).

Legend: ✅ conformant · ◑ deviation (interoperable, documented) · ❌ not
supported by that reference

## Transport & routing

| Behaviour | Rust (this crate) | C# reference | JS reference |
|---|---|---|---|
| `GET …/meta` (root, no trailing slash) | ✅ | ✅ | ❌ 404 |
| `GET …/meta/` (trailing slash) | ✅ (tolerated) | ✅ | ✅ (their canonical form) |
| Form-urlencoded POST (`write`, `invoke`) | ✅ | ✅ | ✅ |
| Encoding of forms that name none | UTF-8 | ISO-8859-1 | UTF-8 |
| Encoding named by the client | ✅ `charset=utf-8` | ✅ `charset=utf-8` | not checked |
| Write form field name | accepts `value` and `Value` | sends `Value`, accepts any case | sends `value` |
| Unroutable URL | 404 with JSON error envelope | 404 HTML page | not checked |
| `Cache-Control: no-cache, no-store` | ✅ | ✅ | not set |

The Rust client tries both root-meta URL forms (`/meta`, then `/meta/`) to
stay interoperable with all references.

## Verbs & envelopes

| Behaviour | Rust | C# | JS |
|---|---|---|---|
| Value envelope `{"Value":…,"Type":…[,"TimeStamp":…}` | ✅ | ✅ | ✅ |
| Null serializes as JSON `null` | ✅ (client also accepts `""`) | ◑ sends `""`, accepts `null` | not checked |
| `meta` always lists `Items`, `Properties`, `Methods` | ✅ | ✅ | not checked |
| Error description in the HTTP status text | ✅ (ASCII, ≤ 200 characters) | ✅ | ✅ |
| Date without time or seconds (ECMAScript 5.1) | ✅ | not checked | not checked |
| Reals keep all digits on every path | ✅ `reals_and_time_spans_keep_every_bit` | ✅ (checked with four values) | ✅ (checked with four values) |
| Number formatting | serde_json emits `25.0` for whole f64 | emits `25` | emits `25` |
| TimeStamp fractional digits | 6 (micros) | 7 (ticks) | variable |
| DateTime round-trip | ✅ both sides parse each other | ✅ | ✅ |
| 404 `WoopsaNotFoundException` for unknown paths | ✅ | ✅ | ✅ |
| 400 `WoopsaInvalidOperationException` — invalid writes/invokes | ✅ | ✅ | ✅ |
| Malformed value write (text into Real) | ✅ 400 `WoopsaInvalidOperationException` | ◑ 500 `WoopsaException` ("Cannot typecast") | ✅ 400 |

Number formatting and timestamp precision are byte-level deviations that both
sides parse without issue — structural comparisons in this crate therefore
compare numerically (see `examples/interop_check.rs`).

## MultiRequest extension

| Behaviour | Rust | C# | JS |
|---|---|---|---|
| Batched verbs with embedded results | ✅ | ✅ | ✅ |
| Embedded per-request error objects (HTTP stays 200) | ✅ | ✅ | ✅ |
| Void method → `"Result": null` | ✅ | ✅ | not checked |
| Echo of request `Id` | ✅ | ✅ | ❌ missing (result objects carry only `Result`) |

The CTT accepts a missing `Id` echo as a documented JS-reference deviation —
the spec's response schema includes `Id`, so the Rust implementation always
echoes it.

## SubscriptionService extension

| Behaviour | Rust | C# | JS |
|---|---|---|---|
| `CreateSubscriptionChannel` / `RegisterSubscription` / `UnregisterSubscription` | ✅ | ✅ | ✅ |
| Immediate initial-value notification on register | ✅ | ✅ | ✅ |
| Change notifications with monotonic `Id` | ✅ | ✅ | ✅ |
| Id range 1 … 1_000_000_000 | ✅ | ✅ | ✅ |
| Overflow → `WoopsaNotificationsLostException`, ack via `LastNotificationId=0` | ✅ | ✅ | ✅ |
| Unacknowledged notifications are delivered again | ✅ | ✅ | ✅ (by source; not observable, see stall below) |
| `PublishInterval` spaces notifications | ✅ | ✅ | ✅ (by source) |
| Non-finite interval (`NaN`, `inf`) | ✅ 400 `WoopsaInvalidOperationException` | ◑ 500 | ✅ 400 |
| `PropertyLink` to another server | ✅ 400, not supported | not checked | rejected |
| `PropertyLink` with the own server URL | ✅ if listed in `SubscriptionConfig::server_urls` | not checked | not checked |
| Acknowledging an id that was not delivered | ✅ deletes nothing | ◑ deletes unseen notifications | not observable |
| Channel idle sweeping (lifetime) | ✅ 20 min (configurable) | ✅ 20 min | ✅ interval cleanup |
| `WaitNotification` answers after ≤ 5 s when idle | ✅ | ✅ | ❌ **long-poll held open** (observed >20 s despite the 5 s timeout in source) |

The JS `WaitNotification` stall is a reference-implementation defect: it takes
the `close` event of the request for a client that has gone, but since Node.js 16
that event also follows a request that was read completely. The Rust client's
per-request timeout (`WoopsaClient::with_request_timeout`) guards against it;
the CTT classifies the resulting timeout as SKIP (server deviation),
not FAIL.

Known limits of the protocol and of this crate:

- If the answer that reports a loss is itself lost while the client's last id is
  0, the repeated call acknowledges the loss unseen. The protocol cannot tell
  the two cases apart.
- After a loss was acknowledged, notifications that were delivered before but
  not acknowledged arrive again.
- `NaN` and infinite reals have no JSON number. The client reports them as an
  error instead of a value.
- Time stamps after 9999-12-30T22:00:00Z, such as `DateTime.MaxValue` of .NET,
  are rejected.

## Authentication

| Behaviour | Rust | C# | JS |
|---|---|---|---|
| HTTP Basic auth | ✅ (`AuthConfig`, 401 + `WWW-Authenticate`) | ✅ (`WWWAuthenticator`, 401 + `WWW-Authenticate`) | ✅ (`basic-auth` middleware) |
| HTTPS | ✅ (feature `tls`) | not built in | not built in |

The specification does not define authentication or transport security; the C#
reference is the yardstick. Both directions are checked with real data, see
[interop-reproduction.md](interop-reproduction.md): the C# client against the
Rust server with Basic and with Basic over HTTPS, the Rust client against the
C# server with Basic.

Character encoding of credentials: the C# server decodes them as ISO-8859-1.
This client sends UTF-8 (RFC 7617), so a C# server rejects names and passwords
with characters outside ASCII. The Rust server accepts both encodings.

## Machines

The feature `machinery` is not part of the WOOPSA specification. It publishes
the information models of the OPC UA companion specifications below
`Machines/<machine>/MachineryBuildingBlocks`:

| Building block | Specification | Covered |
|---|---|---|
| `Identification` | Machinery 1.04 (OPC 40001-1) | nameplate and location |
| `MachineryItemState`, `MachineryOperationMode` | Machinery 1.04 (OPC 40001-1) | current state |
| `JobManagement` | Machinery Jobs 1.0.1, ISA-95 Job Control 2.0.0 (OPC 10031-4) | all methods, states, substates and return codes; events |
| `Monitoring/Process` | Machinery ProcessValues 1.00 | value, setpoint, unit, range, limits, deviations, status |
| `Monitoring/Consumption` | Machinery Energy 1.00, OPC 34100 | metering points per resource |
| `ResultManagement` | Machinery Result 1.01 | metadata, content, all methods except those for files; events |

| OPC UA | WOOPSA |
|---|---|
| object | object with the same name |
| variable of a simple type | property |
| variable with properties of its own | object with `Value`, `EngineeringUnits`, `EURange`, … |
| structure, array | `JsonData` in the verbose JSON encoding of OPC 10000-6, 5.4; the compact one is accepted, too |
| method with one output | method that returns it |
| method with several outputs | method that returns an object with the names of the outputs |
| events | object with `LastEventNumber`, which can be subscribed to, and `GetEvents(After)`, which returns events by number and tells whether some were lost |

A test compares names, order and types of all fields with the published
NodeSets (`src/machinery/nodeset_fields.txt`, made by
`interop/nodeset_fields.py`).

Different from OPC UA or left out:

- The `CurrentState` of the job order receiver is left out. The state of each
  job is in `JobOrderList`.
- Filters for results know comparisons, `Like`, `Between`, `InList`, `IsNull`,
  `And`, `Or` and `Not`. A request with other operators has a negative `Error`.
- Results whose id is empty or contains `/` cannot be part of a path. The
  methods return them, the folder `Results` does not show them.
- Limits against overload: 100 levels of nesting, 16 MiB for all job orders of
  a machine, 1 KiB for the comment of a command (the rest is cut off), 1000 operands in a filter, 1000 characters in a pattern.
- File transfer, components, counters, maintenance and OPC UA alarms.

### Compared with OPC UA

`interop/machinery.sh` operates the Rust example and an OPC UA server, made with
the official .NET packages 2.0.4, in the same way with the same Rust client. A
bridge written in Rust (`interop/opcua-bridge`) translates between OPC UA and
WOOPSA. Compared are: identification, states, process value, setpoint and power;
a job order that uses every field of every structure, also as the .NET SDK
itself has understood it; the 11 methods for job orders in 7 situations each
(unknown order and all six states) with return code and resulting state; the
events and responses of two jobs, one of them interrupted; energy; results with
their methods, filters and handles. Only times and generated ids are ignored.
A second check kills and freezes the OPC UA server and expects errors instead of
old values, a new connection and the hint that events may be lost. A third one
sends the ten job orders of `examples/woodworking` through the bridge: from a
minimal one to 401 materials, with bills of material, nested parameters and all
types. What the OPC UA server has understood must be what was sent.

The answers are the same except for the following points, which the comparison
lists with the expected values. Anything else makes it fail.

| Topic | Rust | .NET packages 2.0.4 |
|---|---|---|
| Texts of states | with the language `en` | without |
| Path to substates | `HasComponent` | `HasSubStateMachine`; the NodeSet has both |
| Names of substates in events | with namespace | without, unlike in its lists |
| Response after `Clear` | removed, as OPC 10031-4, 6.2.7.1 demands | is kept |
| `AcknowledgeResults` with an unknown id | `Error` is not 0, as OPC 40001-101, Table 12 demands | `Error` is 0 |
| Acknowledged results | removed | are kept |
| Unknown result, unknown handle | own numbers below 0 | another number, the call fails |
| Filter with an unknown field | reports an error | finds nothing |
| Filter that finds nothing | with a handle | without |

The packages leave events and responses of job orders to the application, so the
server in `interop/opcua-machinery-server` creates them.
Behind a server that does not send them, the bridge has no events of job orders
either; their states are in `JobOrderList`.

## Clauses of the specification

Every normative clause of [version 1.2.1](SPEC-SNAPSHOT.md) and the test in
`tests/conformance/spec_v1_2_1.rs` that proves it over HTTP. The test
`matrix::lists_every_test` keeps this table and the suite in step.

| Chapter | Clause | Test |
|---|---|---|
| The Woopsa interface | Ten value types | `the_woopsa_interface::ten_value_types_are_published_and_readable` |
| The Woopsa interface | Everything has a name and thus a path | `the_woopsa_interface::members_of_the_root_object_are_reachable` |
| The Woopsa interface | `AsText` does not change unless the value does | `the_woopsa_interface::representation_is_stable` |
| Transport | URL is `{route-prefix}/{verb}/{path}`, separator `/` | `transport::urls_consist_of_prefix_verb_and_path` |
| Transport | The path is a standard HTTP path | `transport::names_with_reserved_characters_are_percent_encoded` |
| Transport | Only GET and POST are used | `transport::other_http_methods_are_rejected` |
| Transport | `read` and `meta` use GET | `transport::read_and_meta_use_get` |
| Transport | `write` and `invoke` use POST, form-urlencoded | `transport::write_and_invoke_use_form_encoded_post` |
| Transport | Not specified: the encoding of forms; the client names UTF-8 | `transport::the_client_names_the_encoding_of_forms` |
| Transport | Numbers use a dot, no thousand separators | `transport::numbers_use_a_dot_and_no_thousand_separators` |
| Serialization | Null | `serialization::null_is_json_null` |
| Serialization | Integer, Real | `serialization::integer_and_real_are_json_numbers` |
| Serialization | DateTime | `serialization::date_time_is_an_iso_8601_string` |
| Serialization | TimeSpan | `serialization::time_span_is_a_number_of_seconds` |
| Serialization | Text, ResourceUrl | `serialization::text_and_resource_url_are_json_strings` |
| Serialization | WoopsaLink | `serialization::woopsa_link_separates_server_and_path` |
| Serialization | JsonData | `serialization::json_data_is_embedded_json` |
| Serialization | All types survive a round trip | `serialization::every_type_round_trips_through_the_client` |
| Verbs | `meta`: blank path is the root | `verb_meta::blank_path_is_the_root` |
| Verbs | `meta`: structure, not recursive | `verb_meta::result_has_the_specified_structure` |
| Verbs | `meta`: lists are never omitted | `verb_meta::empty_lists_are_present` |
| Verbs | `read`: WoopsaValue, optional time stamp | `verbs_read_write_invoke::read_returns_a_woopsa_value` |
| Verbs | `write`: replies with the written value | `verbs_read_write_invoke::write_replies_with_the_written_value` |
| Verbs | `write`: which is the last applied value (1.2.1) | `verbs_read_write_invoke::write_replies_with_the_applied_value` |
| Verbs | `invoke`: arguments and return value | `verbs_read_write_invoke::invoke_passes_arguments_and_returns_the_result` |
| Verbs | `invoke`: void returns no data | `verbs_read_write_invoke::void_methods_return_no_data` |
| Error handling | Not found is 404, on every verb | `error_handling::missing_elements_are_404_on_every_verb` |
| Error handling | Invalid requests are 400 | `error_handling::invalid_requests_are_400` |
| Error handling | Failing user code is reported | `error_handling::failures_in_user_code_are_reported` |
| Error handling | The body is a JSON error | `error_handling::rejected_requests_carry_a_json_error` |
| Error handling | … also for oversized requests | `error_handling::oversized_requests_are_answered_after_reading_them` |
| Error handling | The status text describes the problem | `error_handling::status_text_describes_the_problem` |
| Error handling | Clients handle errors on any verb | `error_handling::the_client_reports_typed_errors` |
| Error handling | Users may define error types | `error_handling::the_client_reports_user_defined_error_types` |
| SubscriptionService | Four methods, on the root object | `subscription_service::publishes_the_four_methods_at_the_root` |
| SubscriptionService | Not offered if not implemented | `subscription_service::extensions_are_absent_when_disabled` |
| SubscriptionService | Channel ids are unique | `subscription_service::channels_are_unique_and_independent` |
| SubscriptionService | Queue size limits stored notifications | `subscription_service::collected_changes_respect_the_queue_size` |
| SubscriptionService | Unused channels are deleted after 20 minutes | `subscription_service::unused_channels_are_deleted` |
| SubscriptionService | Unknown channels are reported | `subscription_service::unknown_channels_are_reported` |
| SubscriptionService | Any property can be registered | `subscription_service::root_properties_can_be_subscribed` |
| SubscriptionService | Link with the URL of this server | `subscription_service::links_to_the_own_server_are_accepted` |
| SubscriptionService | Link to another server | `subscription_service::links_to_other_servers_are_rejected` |
| SubscriptionService | `PublishInterval` is the maximum rate | `subscription_service::publish_interval_limits_the_rate` |
| SubscriptionService | `MonitorInterval` 0: latest change only | `subscription_service::monitor_interval_zero_returns_only_the_latest_change` |
| SubscriptionService | Both intervals 0: one notification | `subscription_service::both_intervals_zero_notify_exactly_once` |
| SubscriptionService | Unregister stops notifications | `subscription_service::unregister_stops_notifications` |
| SubscriptionService | Notification format and ids | `subscription_service::notifications_have_the_specified_format` |
| SubscriptionService | Wait returns as soon as something is available | `subscription_service::wait_returns_as_soon_as_a_value_changes` |
| SubscriptionService | Wait returns empty after 5 seconds | `subscription_service::wait_returns_empty_after_the_timeout` |
| SubscriptionService | Removed only after acknowledgement | `subscription_service::notifications_stay_queued_until_acknowledged` |
| SubscriptionService | Only valid ids acknowledge | `subscription_service::undelivered_ids_acknowledge_nothing` |
| SubscriptionService | Loss is reported until acknowledged with 0 | `subscription_service::overflow_is_reported_until_acknowledged` |
| SubscriptionService | The client starts with 0 and acknowledges | `subscription_service::the_client_acknowledges_as_specified` |
| MultiRequest | Published on the root object | `multi_request::is_published_on_the_root` |
| MultiRequest | Sequential, complete responses, ids kept | `multi_request::executes_all_verbs_in_order` |
| MultiRequest | Void yields `null` | `multi_request::void_methods_yield_null` |
| MultiRequest | Failures are embedded per request | `multi_request::failures_are_embedded_per_request` |
| MultiRequest | Ids are not verified | `multi_request::duplicate_ids_are_not_rejected` |

Notification ids wrap around after 1 000 000 000; that is a unit test in
`src/server/subscription.rs`. More tolerant than required: the server answers
under any one-segment route prefix, ignores the `Content-Type` of a request, and
ignores `Value` and `Arguments` of a MultiRequest entry whose verb does not use
them.

## Conformance summary (2026-12-29)

`interop/run.sh` exchanges real data with the original implementations from
their official packages (NuGet `Woopsa` 1.3.2, npm `woopsa` 1.1.9); CI runs it.

| Direction | Open | Basic | Basic + HTTPS |
|---|---|---|---|
| C# client → Rust server | ✅ | ✅ | ✅ |
| Rust client → C# server | ✅ | ✅ | not built in |
| CTT → Rust server | 22 passed | 24 passed | 24 passed |
| CTT → C# server | 20 passed, 2 skipped | 22 passed, 2 skipped | not built in |
| CTT → JavaScript server | 16 passed, 5 skipped | 18 passed, 5 skipped | not built in |

Skipped are deviations of the reference servers: C# answers malformed writes
with 500 and lets a client acknowledge notifications it has not received.
JavaScript does not answer `WaitNotification` (four checks), and its npm package
expects `Action` instead of `Verb` in a MultiRequest.
