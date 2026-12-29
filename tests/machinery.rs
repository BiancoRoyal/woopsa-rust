//! A machine is operated over HTTP: what a client sends arrives unchanged, the
//! machine does what it is told, and the client sees everything that happens
//! (features `server`, `client` and `machinery`).

use std::collections::HashMap;
use std::net::SocketAddr;
use std::sync::Arc;
use std::time::Duration;

use serde_json::{Value, json};
use woopsa::WoopsaError;
use woopsa::client::WoopsaClient;
use woopsa::machinery::*;
use woopsa::object::WoopsaObject;
use woopsa::server::{SubscriptionConfig, build_router};
use woopsa::value::{WoopsaValue, WoopsaValueType};

/// Both sides of a machine called "Press".
struct Plant {
    jobs: Arc<JobManagement>,
    results: Arc<ResultStore>,
    state: Arc<Current<MachineryItemState>>,
    mode: Arc<Current<OperationMode>>,
    pressure: Arc<ProcessValue>,
    air: Arc<MeteringPoint>,
    client: WoopsaClient,
    machine: MachineClient,
    address: SocketAddr,
    /// Apart from that of the client, so that it can end like a process.
    server: Option<tokio::runtime::Runtime>,
}

fn identification() -> Identification {
    let mut identification = Identification::default();
    identification.manufacturer = LocalizedText::new("de", "Müller & Söhne");
    identification.product_instance_uri = "https://example.com/press/42".into();
    identification.serial_number = "0042".into();
    identification.year_of_construction = Some(2026);
    identification.month_of_construction = Some(12);
    identification.initial_operation_date = Some("2026-12-29T08:15:30.25Z".parse().unwrap());
    identification.location = Some("Hall 3".into());
    identification
}

impl Plant {
    async fn start() -> Self {
        Self::start_at("127.0.0.1:0").await
    }

    async fn start_at(address: &str) -> Self {
        let jobs = Arc::new(JobManagement::default());
        let results = Arc::new(ResultStore::default());
        let state = Arc::new(Current::new(MachineryItemState::NotExecuting));
        let mode = Arc::new(Current::new(OperationMode::Processing));
        let bar = EuInformation::unece("BAR", "bar", "bar");
        let limits = Limits {
            high: Some(200.0),
            ..Limits::default()
        };
        let pressure = ProcessValue::new("PT-101", bar, Range::new(0.0, 250.0))
            .and_then(|value| value.with_limits(limits))
            .and_then(|value| value.with_setpoint(180.0))
            .and_then(ProcessValue::with_writable_setpoint);
        let pressure = Arc::new(pressure.unwrap());
        let measured = [Measurement::Volume, Measurement::Pressure];
        let air = MeteringPoint::new(Resource::CompressedAir, "Main", "Air", &measured);
        let air = Arc::new(air.with_accuracy(AccuracyDomain::Iec, 5));

        let press = Machine::new("Press", &identification())
            .and_then(|machine| machine.with_process_value("Pressure", &pressure))
            .and_then(|machine| machine.with_metering_point(&air))
            .unwrap()
            .with_state(&state)
            .with_operation_mode(&mode)
            .with_jobs(jobs.clone())
            .with_results(results.clone());
        let mut root = WoopsaObject::root();
        root.add_item(Arc::new(machines([press])));
        let address: SocketAddr = address.parse().unwrap();
        let server = tokio::runtime::Runtime::new().unwrap();
        let listening = server.spawn(async move {
            let (_, router) = build_router(root, SubscriptionConfig::default(), true, true);
            let listener = loop {
                // The port may still be in use by the server before.
                match tokio::net::TcpListener::bind(address).await {
                    Ok(listener) => break listener,
                    Err(_) => tokio::time::sleep(Duration::from_millis(10)).await,
                }
            };
            let address = listener.local_addr().unwrap();
            tokio::spawn(woopsa::server::serve_http(listener, router));
            address
        });
        let listening = tokio::time::timeout(Duration::from_secs(10), listening);
        let address = listening.await.expect("the port is in use").unwrap();
        let client = WoopsaClient::new(format!("http://{address}/woopsa")).unwrap();
        Plant {
            jobs,
            results,
            state,
            mode,
            pressure,
            air,
            machine: MachineClient::new(&client, "Machines/Press"),
            client,
            address,
            server: Some(server),
        }
    }

    async fn submit(&self, command: OrderCommand, order: &JobOrder) -> ReturnStatus {
        self.machine.submit(command, order, &[]).await.unwrap()
    }

    async fn control(&self, command: ControlCommand, id: &str) -> ReturnStatus {
        self.machine.control(command, id, &[]).await.unwrap()
    }
}

impl Drop for Plant {
    /// Ends the server together with its open connections.
    fn drop(&mut self) {
        let server = self.server.take().unwrap();
        // Waits, or the server may still answer for a moment. On a thread of its
        // own, because the tests run inside of a runtime.
        let ended = std::thread::spawn(move || server.shutdown_timeout(Duration::from_secs(5)));
        ended.join().unwrap();
    }
}

/// A job order that uses every field of every structure.
fn full_order(id: &str) -> JobOrder {
    let texts = || {
        Some(vec![
            LocalizedText::new("de", "Prüfstück \"A\" & B + 100 %"),
            LocalizedText::new("en", "Sample\n\t日本 \u{1F600}"),
        ])
    };
    let unit = || Some(EuInformation::unece("KGM", "kg", "kilogram"));
    let mut output = OutputInformation::default();
    output.item_number = "I-1".into();
    output.output_info = 6;
    output.lot_number = Some("L-1".into());
    output.serial_number = Some(String::new());

    let mut nested = Parameter::new("Nested", vec![i64::MAX, i64::MIN]);
    nested.subparameters = Some(vec![Parameter::new("Deep", vec!["a", ""].map_strings())]);
    let mut speed = Parameter::new("Speed", 0.1 + 0.2);
    speed.description = texts();
    speed.engineering_units = unit();
    speed.subparameters = Some(vec![nested]);
    let parameters = vec![
        speed,
        Parameter::new("Mode", JobExecutionMode::ProductionMode),
        Parameter::new("Big", u64::MAX),
        Parameter::new("Limit", f64::INFINITY),
        Parameter::new("Flag", true),
        Parameter::new(
            "When",
            "2026-01-31T12:00:00.1234567Z"
                .parse::<jiff::Timestamp>()
                .unwrap(),
        ),
        Parameter::new("Output", Variant::structure(&output)),
        Parameter::new("Outputs", Variant::structures(&[output.clone(), output])),
        Parameter::new("Nothing", Variant::default()),
    ];

    let mut detail = Property::new("Colour", "red");
    detail.subproperties = Some(vec![Property::new("Code", 7i16)]);
    detail.description = texts();
    detail.engineering_units = unit();
    let properties = || Some(vec![detail.clone()]);

    let mut master = WorkMaster::default();
    master.id = "Recipe".into();
    master.description = Some("Recipe 1".into());
    master.parameters = Some(vec![Parameter::new("Depth", 3u8)]);
    let mut person = Personnel::default();
    person.id = "P".into();
    person.description = texts();
    person.personnel_use = Some("Operator".into());
    person.quantity = Some("1.50".into());
    person.engineering_units = unit();
    person.properties = properties();
    let mut equipment = Equipment::default();
    equipment.id = "E".into();
    equipment.equipment_use = Some("Tool".into());
    equipment.properties = properties();
    let mut asset = PhysicalAsset::default();
    asset.id = "A".into();
    asset.physical_asset_use = Some("Fixture".into());
    let mut material = Material::default();
    material.material_class_id = Some("Steel".into());
    material.material_definition_id = Some("S235".into());
    material.material_lot_id = Some("Lot".into());
    material.material_sublot_id = Some("Sublot".into());
    material.material_use = Some("Consumed".into());
    material.quantity = Some("12.5".into());
    material.engineering_units = unit();
    material.properties = Some(vec![]);

    let mut order = JobOrder::new(id);
    order.description = texts();
    order.work_master_id = Some(vec![master]);
    order.start_time = Some("2026-12-29T10:00:00Z".parse().unwrap());
    order.end_time = Some("2026-12-29T10:00:00.0000001Z".parse().unwrap());
    order.priority = Some(-3);
    order.job_order_parameters = Some(parameters);
    order.personnel_requirements = Some(vec![person]);
    order.equipment_requirements = Some(vec![equipment]);
    order.physical_asset_requirements = Some(vec![asset]);
    order.material_requirements = Some(vec![material]);
    order
}

trait MapStrings {
    fn map_strings(self) -> Vec<String>;
}

impl MapStrings for Vec<&str> {
    fn map_strings(self) -> Vec<String> {
        self.into_iter().map(str::to_string).collect()
    }
}

#[tokio::test]
async fn a_full_job_order_arrives_unchanged() {
    let plant = Plant::start().await;
    let order = full_order("4711/a b?#%");
    assert!(
        plant
            .submit(OrderCommand::StoreAndStart, &order)
            .await
            .is_success()
    );
    // on the side of the machine
    assert_eq!(plant.jobs.next().as_ref(), Some(&order));
    // and back at the client
    let listed = plant.machine.job_orders().await.unwrap();
    assert_eq!(listed.len(), 1);
    assert_eq!(listed[0].job_order, order);
    assert_eq!(
        State::job_state(&listed[0].state),
        Some(JobState::AllowedToStart)
    );
    assert_eq!(State::substate(&listed[0].state), Some(Substate::Waiting));

    let mut updated = order.clone();
    updated.priority = Some(i16::MAX);
    assert!(
        plant
            .submit(OrderCommand::Update, &updated)
            .await
            .is_success()
    );
    assert_eq!(plant.jobs.next(), Some(updated));
}

/// What other clients see and send: plain JSON as OPC UA defines it.
#[tokio::test]
async fn the_wire_format_is_that_of_opc_ua() {
    let plant = Plant::start().await;
    let order = json!({
        "JobOrderID": "1",
        "Description": [{"Locale": "en", "Text": "First"}],
        "StartTime": "2026-12-29T10:00:00Z",
        "Priority": 5,
        "JobOrderParameters": [
            {"ID": "RunsPlanned", "Value": {"UaType": 7, "Value": 3}},
            {"ID": "Total", "Value": {"UaType": 9, "Value": "18446744073709551615"}},
        ],
    });
    let control = "Machines/Press/MachineryBuildingBlocks/JobManagement/JobOrderControl";
    let arguments = HashMap::from([
        (
            "JobOrder".to_string(),
            WoopsaValue::from_json_value(order.clone()).unwrap(),
        ),
        (
            "Comment".to_string(),
            WoopsaValue::from_json_value(Value::Null).unwrap(),
        ),
    ]);
    let answer = plant
        .client
        .invoke(&format!("{control}/Store"), &arguments)
        .await
        .unwrap();
    assert_eq!(answer.value_type(), WoopsaValueType::Integer);
    assert_eq!(answer.as_i64().unwrap(), 1);

    let list = plant
        .client
        .read(&format!("{control}/JobOrderList"))
        .await
        .unwrap();
    let expected = json!([{
        "JobOrder": order,
        "State": [
            {
                "BrowsePath": null,
                "StateText": {"Locale": "en", "Text": "NotAllowedToStart"},
                "StateNumber": 1,
            },
            {
                "BrowsePath": {"Elements": [{
                    "ReferenceTypeId": "i=47",
                    "IsInverse": false,
                    "IncludeSubtypes": true,
                    "TargetName": "nsu=http://opcfoundation.org/UA/ISA95-JOBCONTROL_V2/;\
                                   NotAllowedToStartSubstates",
                }]},
                "StateText": {"Locale": "en", "Text": "Waiting"},
                "StateNumber": 1,
            },
        ],
    }]);
    assert_eq!(list.as_json().unwrap(), expected);

    let arguments_by_id = HashMap::from([("JobOrderID".to_string(), "7".into())]);
    let unknown = plant.client.invoke(
        "Machines/Press/MachineryBuildingBlocks/JobManagement/JobOrderResults/\
         RequestJobResponseByJobOrderID",
        &arguments_by_id,
    );
    let expected = json!({"JobResponse": null, "ReturnStatus": "2"});
    assert_eq!(unknown.await.unwrap().as_json().unwrap(), expected);

    // Mistakes are named and change nothing.
    for (wrong, message) in [
        (
            json!({"JobOrderID": 2}),
            "JobOrder.JobOrderID: expected a string",
        ),
        (
            json!({"JobOrderId": "2"}),
            "JobOrder.JobOrderId: unknown field",
        ),
        (json!([]), "expected an object"),
    ] {
        let mut arguments = arguments.clone();
        arguments.insert(
            "JobOrder".into(),
            WoopsaValue::from_json_value(wrong).unwrap(),
        );
        let error = plant
            .client
            .invoke(&format!("{control}/Store"), &arguments)
            .await;
        let error = error.unwrap_err().to_string();
        assert!(error.contains(message), "{error}");
    }
    assert_eq!(plant.jobs.job_orders().unwrap().len(), 1);
}

/// Machine side: executes one order, waiting for whatever the client does.
fn work(jobs: &JobManagement, results: &ResultStore) {
    let mut version = jobs.version();
    let order = loop {
        if let Some(order) = jobs.begin_next() {
            break order;
        }
        version = jobs.wait_for_change(version, Duration::from_secs(10));
    };
    let id = order.job_order_id;
    // Wait until the client has paused and resumed the job.
    let mut paused = false;
    loop {
        let version = jobs.version();
        match jobs.state(&id) {
            Some((JobState::Interrupted, _)) => paused = true,
            Some((JobState::Running, _)) if paused => break,
            Some((JobState::Running, _)) => {}
            other => panic!("unexpected state {other:?}"),
        }
        jobs.wait_for_change(version, Duration::from_secs(10));
    }
    jobs.update_response(&id, |response| {
        response.set_data("GoodQuantity", 3.0);
        response.set_data("JobResult", JobResult::Successful);
    })
    .unwrap();
    let mut result = ResultData::new("R-1", vec![Variant::from(vec![1.5, 2.5]), "ok".into()]);
    result.result_meta_data.job_id = Some(id.clone());
    result.result_meta_data.result_evaluation = Some(ResultEvaluation::OK);
    results.add(result).unwrap();
    jobs.finish(&id).unwrap();
}

#[tokio::test]
async fn a_client_follows_a_job_from_order_to_result() {
    let plant = Plant::start().await;
    let mut events = plant.machine.job_events().await.unwrap();
    let mut result_events = plant.machine.result_events().await.unwrap();
    let (jobs, results) = (plant.jobs.clone(), plant.results.clone());
    let machine = std::thread::spawn(move || work(&jobs, &results));

    assert!(
        plant
            .submit(OrderCommand::Store, &JobOrder::new("1"))
            .await
            .is_success()
    );
    let duplicate = plant.submit(OrderCommand::Store, &JobOrder::new("1")).await;
    assert_eq!(duplicate, ReturnStatus::UNABLE_TO_ACCEPT);
    let too_early = plant.control(ControlCommand::Pause, "1").await;
    assert_eq!(too_early, ReturnStatus::INVALID_STATUS);
    let unknown = plant.control(ControlCommand::Start, "2").await;
    assert_eq!(unknown, ReturnStatus::UNKNOWN_JOB_ORDER);
    assert!(plant.control(ControlCommand::Start, "1").await.is_success());

    let mut states = Vec::new();
    let mut last_response = None;
    while states.last() != Some(&(JobState::Ended, Some(Substate::Completed))) {
        let page = tokio::time::timeout(Duration::from_secs(20), events.next());
        let page = page.await.expect("the machine hangs").unwrap();
        assert!(!page.lost);
        for record in page.events {
            let state = State::job_state(&record.event.job_state).unwrap();
            states.push((state, State::substate(&record.event.job_state)));
            assert_eq!(record.event.job_order.job_order_id, "1");
            last_response = record.event.job_response;
            let response = last_response.as_ref();
            let reason = response.and_then(|response| response.data("ReasonForStateChange"));
            let paused = state == JobState::Interrupted;
            assert_eq!(reason.is_some(), paused);
            assert!(
                reason.is_none_or(|reason| *reason == LocalizedText::new("en", "coffee").into())
            );
            match state {
                JobState::Running
                    if !states.contains(&(JobState::Interrupted, Some(Substate::Suspended))) =>
                {
                    let reason = [LocalizedText::new("en", "coffee")];
                    let paused = plant.machine.control(ControlCommand::Pause, "1", &reason);
                    assert!(paused.await.unwrap().is_success());
                }
                JobState::Interrupted => {
                    assert!(
                        plant
                            .control(ControlCommand::Resume, "1")
                            .await
                            .is_success()
                    );
                }
                _ => {}
            }
        }
    }
    machine.join().unwrap();
    assert_eq!(
        states,
        [
            (JobState::NotAllowedToStart, Some(Substate::Waiting)),
            (JobState::AllowedToStart, Some(Substate::Waiting)),
            (JobState::Running, None),
            (JobState::Interrupted, Some(Substate::Suspended)),
            (JobState::Running, None),
            (JobState::Ended, Some(Substate::Completed)),
        ]
    );

    // The response is the same in all four ways to get it.
    let response = last_response.unwrap();
    assert_eq!(response.data("GoodQuantity"), Some(&3.0.into()));
    assert_eq!(response.data("JobResult"), Some(&1.into()));
    assert!(response.start_time.unwrap() <= response.end_time.unwrap());
    let success = ReturnStatus::SUCCESS;
    let by_id = plant.machine.job_response("1").await.unwrap();
    assert_eq!(by_id, (Some(response.clone()), success));
    let ended = State::entries(JobState::Ended, Some(Substate::Completed));
    let by_state = plant.machine.job_responses_in(&ended).await.unwrap();
    assert_eq!(by_state, (vec![response.clone()], success));
    assert_eq!(plant.machine.job_responses().await.unwrap(), [response]);

    // The result belongs to the job.
    let page = result_events.next().await.unwrap();
    let result = &page.events[0].event.result;
    let mut query = ResultQuery::new(ContentFilter::field("JobId", FilterOperator::Equals, "1"));
    query.ordered_by = vec![ordered_by("CreationTime")];
    let found = plant.machine.find_results(&query).await.unwrap();
    assert_eq!(
        (found.result_ids.as_slice(), found.error),
        (&["R-1".to_string()][..], 0)
    );
    let latest = plant.machine.latest_result(0).await.unwrap();
    assert_eq!(latest.result.as_ref(), Some(result));
    let by_id = plant.machine.result("R-1", 1000).await.unwrap();
    assert_eq!(by_id.result.as_ref(), Some(result));
    assert_eq!(
        by_id.result.unwrap().result_content[0]
            .get::<Vec<f64>>()
            .unwrap(),
        [1.5, 2.5]
    );
    assert_eq!(plant.machine.release_result(by_id.handle).await.unwrap(), 0);
    assert_ne!(plant.machine.release_result(by_id.handle).await.unwrap(), 0);
    let ids = ["R-1".to_string(), "R-2".to_string()];
    let answer = plant.machine.acknowledge_results(&ids).await.unwrap();
    assert_eq!(answer.error_per_result_id, [0, UNKNOWN_RESULT]);
    assert_eq!(
        plant.machine.latest_result(0).await.unwrap().error,
        UNKNOWN_RESULT
    );

    assert!(plant.control(ControlCommand::Clear, "1").await.is_success());
    assert_eq!(plant.machine.job_orders().await.unwrap(), []);
    assert_eq!(plant.machine.job_responses().await.unwrap(), []);
}

#[tokio::test]
async fn monitoring_shows_what_the_machine_reports() {
    let plant = Plant::start().await;
    let machine = &plant.machine;
    assert_eq!(
        MachineClient::machines(&plant.client).await.unwrap(),
        ["Press"]
    );
    assert_eq!(machine.identification().await.unwrap(), identification());
    let blocks = machine.building_blocks().await.unwrap();
    assert_eq!(
        blocks,
        [
            "Identification",
            "MachineryItemState",
            "MachineryOperationMode",
            "JobManagement",
            "ResultManagement",
            "Monitoring"
        ]
    );
    for state in MachineryItemState::ALL {
        plant.state.set(*state);
        assert_eq!(machine.state().await.unwrap(), *state);
    }
    for mode in OperationMode::ALL {
        plant.mode.set(*mode);
        assert_eq!(machine.operation_mode().await.unwrap(), *mode);
    }
    plant.state.set(None);
    assert!(machine.state().await.is_err());

    assert_eq!(machine.process_values().await.unwrap(), ["Pressure"]);
    let unknown = machine.process_value("Pressure").await.unwrap();
    assert_eq!(
        (unknown.value, unknown.status),
        (None, ProcessValueStatus::Unknown)
    );
    plant.pressure.set(201.25).unwrap();
    let reading = machine.process_value("Pressure").await.unwrap();
    assert_eq!(reading.value, Some(201.25));
    assert_eq!(reading.status, ProcessValueStatus::AboveHighLimit);
    assert_eq!(reading.setpoint, Some(180.0));
    assert_eq!(reading.unit, EuInformation::unece("BAR", "bar", "bar"));
    assert_eq!(reading.range, Range::new(0.0, 250.0));
    assert_eq!(reading.signal_tag, "PT-101");
    // The setpoint goes the other way.
    assert_eq!(
        machine.set_setpoint("Pressure", 150.5).await.unwrap(),
        150.5
    );
    assert_eq!(plant.pressure.setpoint(), Some(150.5));
    assert!(machine.set_setpoint("Pressure", 251.0).await.is_err());
    assert_eq!(plant.pressure.setpoint(), Some(150.5));

    plant.air.set(Measurement::Volume, 0.125).unwrap();
    let air = Resource::CompressedAir;
    let volume = machine.measurement(air, "Main", Measurement::Volume).await;
    assert_eq!(volume.unwrap(), 0.125);
    let pressure = machine
        .measurement(air, "Main", Measurement::Pressure)
        .await;
    assert!(pressure.is_err(), "nothing has been measured yet");
    let mass = machine.measurement(air, "Main", Measurement::Mass).await;
    assert!(matches!(mass, Err(WoopsaError::NotFound(_))));
}

/// What one client sends must not keep the others from reading.
#[tokio::test]
async fn deeply_nested_orders_do_not_break_other_clients() {
    let plant = Plant::start().await;
    let mut events = plant.machine.job_events().await.unwrap();
    let mut accepted = 0;
    for depth in 1..100 {
        let nest = |inner, _| {
            let mut parameter = Parameter::new("Deep", 1);
            parameter.subparameters = Some(vec![inner]);
            parameter
        };
        let mut order = JobOrder::new(depth.to_string());
        let innermost = Parameter::new("Deep", 1);
        order.job_order_parameters = Some(vec![(1..depth).fold(innermost, nest)]);
        let submitted = plant.machine.submit(OrderCommand::Store, &order, &[]);
        if submitted.await.is_ok_and(ReturnStatus::is_success) {
            accepted += 1;
        }
    }
    assert!(accepted >= 40, "{accepted}");
    assert_eq!(plant.machine.job_orders().await.unwrap().len(), accepted);
    let mut seen = 0;
    while seen < accepted {
        seen += events.next().await.unwrap().events.len();
    }
}

/// Many clients submit at once: every order exists exactly once.
#[tokio::test(flavor = "multi_thread")]
async fn orders_of_many_clients_are_neither_lost_nor_doubled() {
    let plant = Plant::start().await;
    let mut events = plant.machine.job_events().await.unwrap();
    let mut clients = tokio::task::JoinSet::new();
    for client in 0..8 {
        let machine = plant.machine.clone();
        clients.spawn(async move {
            let mut accepted = 0;
            for number in 0..12 {
                // Each id is used by two clients, only one of them succeeds.
                let order = JobOrder::new(format!("{}-{number}", client / 2));
                let status = machine.submit(OrderCommand::StoreAndStart, &order, &[]);
                match status.await.unwrap() {
                    ReturnStatus::SUCCESS => accepted += 1,
                    status => assert_eq!(status, ReturnStatus::UNABLE_TO_ACCEPT),
                }
            }
            accepted
        });
    }
    assert_eq!(clients.join_all().await.iter().sum::<usize>(), 48);
    let mut seen = Vec::new();
    while seen.len() < 48 {
        let page = events.next().await.unwrap();
        assert!(!page.lost);
        seen.extend(
            page.events
                .into_iter()
                .map(|record| record.event.job_order.job_order_id),
        );
    }
    let mut listed: Vec<_> = (plant.machine.job_orders().await.unwrap().into_iter())
        .map(|entry| entry.job_order.job_order_id)
        .collect();
    listed.sort();
    seen.sort();
    assert_eq!(seen, listed);
    listed.dedup();
    assert_eq!(listed.len(), 48);
}

#[tokio::test]
async fn a_client_notices_that_the_machine_was_restarted() {
    let plant = Plant::start().await;
    let mut events = plant.machine.job_events().await.unwrap();
    assert!(
        plant
            .submit(OrderCommand::Store, &JobOrder::new("old"))
            .await
            .is_success()
    );
    assert_eq!(events.next().await.unwrap().events.len(), 1);
    // This one happens without the client having asked for it.
    assert!(
        plant
            .submit(OrderCommand::Store, &JobOrder::new("missed"))
            .await
            .is_success()
    );

    let address = plant.address.to_string();
    drop(plant);
    let plant = Plant::start_at(&address).await;
    let page = tokio::time::timeout(Duration::from_secs(30), events.next());
    assert!(page.await.expect("no answer").unwrap().lost);
    assert!(
        plant
            .submit(OrderCommand::Store, &JobOrder::new("new"))
            .await
            .is_success()
    );
    let page = tokio::time::timeout(Duration::from_secs(30), events.next());
    let page = page.await.expect("no event").unwrap();
    assert!(!page.lost);
    assert_eq!(page.events[0].event.job_order.job_order_id, "new");
}
