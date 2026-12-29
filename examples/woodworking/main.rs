//! Works off a list of job orders of a woodworking shop over HTTP, from the
//! simplest to one with every kind of structure of OPC UA for Machinery, and
//! checks everything that arrives on either side.
//!
//! ```text
//! cargo run --example woodworking --features server,client,machinery
//! ```
//!
//! `12345` is the example of the specification (OPC 40001-3, annex B.3): a tree
//! becomes a shelf floor, four table legs and a bag of chips.

mod machine;
mod orders;

use std::collections::HashMap;
use std::sync::Arc;
use std::time::Duration;

use woopsa::WoopsaObject;
use woopsa::client::WoopsaClient;
use woopsa::machinery::{
    BomComponentInformation, BomInformation, ControlCommand, Encoding, JobOrder, JobResponse,
    JobResult, JobState, LocalizedText, MachineClient, MachineryItemState, Material, OperationMode,
    OrderCommand, OutputInformation, ProcessIrregularity, ResultEvaluation, ReturnStatus, State,
    Variant, machines,
};
use woopsa::server::{SubscriptionConfig, build_router, serve_http};

use machine::{Shop, identification, property};
use orders::{BY_LOT, BY_SERIAL_NUMBER, PRODUCED, SEQUENCE, cubic_metres, item, material, pieces};

type Error = Box<dyn std::error::Error + Send + Sync>;

macro_rules! check {
    ($left:expr, $right:expr, $($what:tt)+) => {{
        let (left, right) = (&$left, &$right);
        if left != right {
            let what = format!($($what)+);
            return Err(format!("{what}:\n  {left:?}\nis not\n  {right:?}").into());
        }
    }};
}

#[tokio::main]
#[allow(dead_code)] // the test calls `run` itself
async fn main() -> Result<(), Error> {
    run().await
}

/// Runs, completed runs, produced materials and entries of the bill of material.
const EXPECTED: [(&str, u32, usize, usize); 9] = [
    ("Dowel", 1, 0, 0),
    ("BroomHandles", 3, 0, 0),
    ("CuttingBoards", 2, 0, 0),
    ("12345", 1, 3, 2),
    ("OakTable", 1, 1, 1),
    ("ToyTrain", 2, 0, 0),
    ("WindowFrame", 1, 0, 0),
    ("GuitarBody", 1, 1, 1),
    ("LogHouse", 1, 400, 400),
];

pub async fn run() -> Result<(), Error> {
    let shop = Arc::new(Shop::new());
    let mut root = WoopsaObject::root();
    root.add_item(Arc::new(machines([shop.machine()?])));
    let (_state, router) = build_router(root, SubscriptionConfig::default(), true, true);
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await?;
    let url = format!("http://{}/woopsa", listener.local_addr()?);
    tokio::spawn(serve_http(listener, router));
    std::thread::spawn({
        let shop = shop.clone();
        move || shop.run()
    });

    let client = WoopsaClient::new(&url)?;
    let machine = MachineClient::new(&client, "Machines/WoodShop");
    let mut events = machine.job_events().await?;
    let sent = orders::all();

    let impossible = orders::impossible();
    let refused = machine.submit(OrderCommand::Store, &impossible, &[]);
    check!(
        refused.await?,
        ReturnStatus::UNABLE_TO_ACCEPT,
        "an impossible order"
    );
    for order in &sent {
        let status = machine.submit(OrderCommand::Store, order, &[]).await?;
        check!(
            status,
            ReturnStatus::SUCCESS,
            "Store {}",
            order.job_order_id
        );
    }
    // Every field of every order comes back as it was sent, sorted.
    let listed = machine.job_orders().await?;
    let ids: Vec<_> = listed
        .iter()
        .map(|job| &*job.job_order.job_order_id)
        .collect();
    check!(ids, SEQUENCE.to_vec(), "sequence of the list");
    for order in &sent {
        let stored = listed
            .iter()
            .find(|job| job.job_order.job_order_id == order.job_order_id);
        check!(
            stored.map(|job| &job.job_order),
            Some(order),
            "stored order"
        );
    }
    for order in &sent {
        let id = &order.job_order_id;
        let status = machine.control(ControlCommand::Start, id, &[]).await?;
        check!(status, ReturnStatus::SUCCESS, "Start {id}");
    }
    check!(
        machine.job_responses().await?.len(),
        0,
        "nothing begins during setup"
    );
    shop.mode.set(OperationMode::Processing);

    let mut history: HashMap<String, Vec<JobState>> = HashMap::new();
    let mut begun = Vec::new();
    let mut ended = 0;
    let everything = async {
        while ended < sent.len() {
            let page = events.next().await?;
            check!(page.lost, false, "events were lost");
            for record in page.events {
                let id = record.event.job_order.job_order_id;
                let state = State::job_state(&record.event.job_state).ok_or("an unknown state")?;
                let states = history.entry(id.clone()).or_default();
                if state == JobState::Running && !states.contains(&state) {
                    begun.push(id.clone());
                    match id.as_str() {
                        "GuitarBody" => inspect(&machine, &id).await?,
                        "Veneer" => stop_after(&machine, &id, 3).await?,
                        _ => {}
                    }
                }
                ended += usize::from(state == JobState::Ended);
                states.push(state);
            }
        }
        Ok::<_, Error>(())
    };
    let limit = Duration::from_secs(60);
    (tokio::time::timeout(limit, everything).await).map_err(|_| "this takes too long")??;
    check!(begun, SEQUENCE.to_vec(), "sequence of the execution");

    println!(
        "{:<14} {:>9} {:>6} {:>10} {:>5}  result",
        "job", "bytes", "runs", "materials", "BOM"
    );
    for id in begun {
        let order = sent
            .iter()
            .find(|order| order.job_order_id == id)
            .ok_or("unknown")?;
        let response = finished(&machine, &id).await?;
        check_history(&id, &history[&id])?;
        check_response(order, &response)?;
        check_result(&machine, &id, &response).await?;
        println!(
            "{id:<14} {:>9} {:>6} {:>10} {:>5}  {:?}",
            order.to_json().to_string().len(),
            response
                .data("RunsCompleted")
                .map_or(0.0, |runs| runs.as_f64().unwrap_or(0.0)),
            response.material_actuals.as_ref().map_or(0, Vec::len),
            bill(&response)?.len(),
            job_result(&response)?,
        );
        let status = machine.control(ControlCommand::Clear, &id, &[]).await?;
        check!(status, ReturnStatus::SUCCESS, "Clear {id}");
    }
    check!(
        machine.job_orders().await?.len(),
        0,
        "orders after clearing"
    );
    check!(
        machine.job_responses().await?.len(),
        0,
        "responses after clearing"
    );
    println!("ALL OK");
    Ok(())
}

/// Looks at the first piece while the machine stands still.
async fn inspect(machine: &MachineClient, id: &str) -> Result<(), Error> {
    let reason = [LocalizedText::new("de", "Erstes Stück prüfen")];
    let status = machine.control(ControlCommand::Pause, id, &reason).await?;
    check!(status, ReturnStatus::SUCCESS, "Pause {id}");
    while machine.state().await? != MachineryItemState::NotExecuting {
        tokio::time::sleep(Duration::from_millis(5)).await;
    }
    let (response, _) = machine.job_response(id).await?;
    let response = response.ok_or("no response while paused")?;
    let given = response.data("ReasonForStateChange").ok_or("no reason")?;
    check!(
        given.get::<LocalizedText>()?,
        reason[0],
        "reason for the pause"
    );
    let status = machine.control(ControlCommand::Resume, id, &[]).await?;
    check!(status, ReturnStatus::SUCCESS, "Resume {id}");
    Ok(())
}

async fn stop_after(machine: &MachineClient, id: &str, runs: u32) -> Result<(), Error> {
    loop {
        let (response, _) = machine.job_response(id).await?;
        let completed = response
            .as_ref()
            .and_then(|r| r.data("RunsCompleted")?.as_f64());
        if completed >= Some(runs.into()) {
            break;
        }
        tokio::time::sleep(Duration::from_millis(5)).await;
    }
    let status = machine.control(ControlCommand::Stop, id, &[]).await?;
    check!(status, ReturnStatus::SUCCESS, "Stop {id}");
    Ok(())
}

/// The response once it is complete; a stopped job ends a moment earlier.
async fn finished(machine: &MachineClient, id: &str) -> Result<JobResponse, Error> {
    for _ in 0..500 {
        let (response, status) = machine.job_response(id).await?;
        check!(status, ReturnStatus::SUCCESS, "response of {id}");
        if let Some(response) = response.filter(|r| r.data("JobResult").is_some()) {
            return Ok(response);
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    Err(format!("{id} is never finished").into())
}

fn check_history(id: &str, states: &[JobState]) -> Result<(), Error> {
    let mut expected = vec![
        JobState::NotAllowedToStart,
        JobState::AllowedToStart,
        JobState::Running,
    ];
    if id == "GuitarBody" {
        expected.extend([JobState::Interrupted, JobState::Running]);
    }
    expected.push(JobState::Ended);
    check!(states, expected, "states of {id}");
    Ok(())
}

fn job_result(response: &JobResponse) -> Result<JobResult, Error> {
    let number = response.data("JobResult").ok_or("no JobResult")?.get()?;
    Ok(JobResult::from_number(number).ok_or("an unknown JobResult")?)
}

fn bill(response: &JobResponse) -> Result<Vec<BomInformation>, Error> {
    let bill = response.data("AsBuiltBOM").map(Variant::get_structures);
    Ok(bill.transpose()?.unwrap_or_default())
}

fn check_response(order: &JobOrder, response: &JobResponse) -> Result<(), Error> {
    let id = order.job_order_id.as_str();
    let number = |name: &str| response.data(name).and_then(Variant::as_f64);
    let runs = number("RunsCompleted").unwrap_or_default();
    let materials = response.material_actuals.as_deref().unwrap_or_default();
    let bill = bill(response)?;
    if id == "Veneer" {
        check!(runs >= 3.0, true, "runs of {id}");
    } else {
        let actual = (id, runs as u32, materials.len(), bill.len());
        check!(EXPECTED.contains(&actual), true, "{actual:?} as expected");
    }
    let expected = match id {
        "GuitarBody" => JobResult::Unsuccessful,
        _ => JobResult::Successful,
    };
    check!(job_result(response)?, expected, "result of {id}");
    let per_run = if id == "BroomHandles" { 4.0 } else { 1.0 };
    check!(
        number("ProducedQuantity"),
        Some(runs * per_run),
        "quantity of {id}"
    );
    check!(
        response.start_time <= response.end_time,
        true,
        "times of {id}"
    );
    check!(
        response.personnel_actuals,
        order.personnel_requirements,
        "personnel of {id}"
    );
    check!(
        response.equipment_actuals,
        order.equipment_requirements,
        "equipment of {id}"
    );
    check!(
        response.physical_asset_actuals,
        order.physical_asset_requirements,
        "physical assets of {id}"
    );
    match id {
        "12345" => check_tree(materials, &bill)?,
        "GuitarBody" => {
            check!(number("GoodQuantity"), Some(0.0), "good guitars");
            let found = property(&materials[0], "ProcessIrregularity");
            check!(
                found,
                Some(&ProcessIrregularity::Detected.into()),
                "irregularity"
            );
            check!(response.data("WwRepair"), Some(&true.into()), "repair");
        }
        "LogHouse" => {
            let last = identification(&materials[399]);
            check!(
                last.serial_number.as_deref(),
                Some("LH1-400"),
                "the last beam"
            );
        }
        _ => {}
    }
    Ok(())
}

/// OPC 40001-3, annex B.3, table 30, written down apart from the machine.
fn check_tree(materials: &[Material], bill: &[BomInformation]) -> Result<(), Error> {
    let planned = orders::tree().material_requirements.unwrap_or_default();
    let actuals = [
        // item, OutputInfo, lot, serial number, quantity, unit, location
        (
            "Shelf_Floor_0010",
            0,
            Some("Forest_Spruce_ShelfFloor_1245"),
            Some("FSSF_1234568"),
            "1",
            pieces(),
            "Cutting_line_output_1",
        ),
        (
            "Table_Leg_012",
            BY_LOT,
            Some("Forest_Spruce_TableLeg_124"),
            None,
            "4",
            pieces(),
            "Cutting_line_output_2",
        ),
        (
            "SpruceChips_012",
            0,
            None,
            Some("Bag_12345"),
            "1.75",
            cubic_metres(),
            "BagFiller_output_1",
        ),
    ];
    for (index, (number, info, lot, serial, quantity, unit, location)) in
        actuals.into_iter().enumerate()
    {
        let mut made: OutputInformation = item(number);
        made.output_info = info;
        made.lot_number = lot.map(Into::into);
        made.serial_number = serial.map(Into::into);
        if number != "SpruceChips_012" {
            made.order_number = Some("Order_Forest_Utilize_01".into());
        }
        // The dimensions are the planned ones; entry 0 is the tree itself.
        let dimensions = planned[index + 1].properties.iter().flatten();
        let dimensions = dimensions.filter(|p| p.id.starts_with("Param_")).cloned();
        let expected = material(
            PRODUCED,
            quantity,
            unit,
            &made,
            location,
            dimensions.collect(),
        );

        let mut actual = materials[index].clone();
        for time in ["StartTime", "EndTime"] {
            let time = property(&actual, time).ok_or("no time of the output")?;
            time.get::<jiff::Timestamp>()?;
        }
        let properties = actual.properties.iter_mut();
        properties.for_each(|p| p.retain(|p| p.id != "StartTime" && p.id != "EndTime"));
        check!(actual, expected, "{number}");
    }

    let expected: Vec<BomInformation> = [
        ("Shelf_Floor_0010", "Forest_Spruce_ShelfFloor_1245"),
        ("Table_Leg_012", "Forest_Spruce_TableLeg_124"),
    ]
    .map(|(number, lot)| {
        let mut trunk = BomComponentInformation::default();
        trunk.identification = item("TreeTrunk");
        trunk.identification.output_info = BY_SERIAL_NUMBER;
        trunk.identification.serial_number = Some("TreeTrunk_Sepp123".into());
        trunk.quantity = 1.0;
        trunk.engineering_units = pieces();
        let mut bill = BomInformation::default();
        bill.identification = item(number);
        bill.identification.output_info = BY_LOT;
        bill.identification.lot_number = Some(lot.into());
        bill.component_information = vec![trunk];
        bill
    })
    .into();
    check!(bill, expected, "bill of material of the tree");
    Ok(())
}

async fn check_result(
    machine: &MachineClient,
    id: &str,
    response: &JobResponse,
) -> Result<(), Error> {
    let answer = machine.result(&format!("{id}-result"), 0).await?;
    let result = answer.result.ok_or_else(|| format!("no result of {id}"))?;
    check!(
        result.result_meta_data.job_id.as_deref(),
        Some(id),
        "job of the result"
    );
    let expected = match id {
        "GuitarBody" => ResultEvaluation::NotOK,
        _ => ResultEvaluation::OK,
    };
    check!(
        result.result_meta_data.result_evaluation,
        Some(expected),
        "evaluation of {id}"
    );
    let made: Vec<Material> = result.result_content[1].get_structures()?;
    let actuals = response.material_actuals.clone().unwrap_or_default();
    check!(made, actuals, "materials in the result of {id}");
    machine.release_result(answer.handle).await?;
    Ok(())
}
