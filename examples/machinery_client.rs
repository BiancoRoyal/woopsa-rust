//! Lets the example `machinery_server` execute a job order and follows it until
//! the result is there.
//!
//! ```text
//! cargo run --example machinery_client --features client,machinery
//! ```
//!
//! `WOOPSA_URL` changes the server, `WOOPSA_MACHINE` the path of the machine.

use woopsa::client::WoopsaClient;
use woopsa::machinery::{
    ContentFilter, ControlCommand, FilterOperator, JobOrder, JobState, LocalizedText,
    MachineClient, Measurement, OrderCommand, Parameter, Resource, ResultQuery, State,
};

#[tokio::main]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    let setting = |name: &str, default: &str| std::env::var(name).unwrap_or(default.into());
    let client = WoopsaClient::new(setting("WOOPSA_URL", "http://localhost:8080/woopsa"))?;
    let machine = MachineClient::new(&client, &setting("WOOPSA_MACHINE", "Machines/Press"));

    let identification = machine.identification().await?;
    println!(
        "{} {}, state: {:?}, mode: {:?}",
        identification.manufacturer.text,
        identification.serial_number,
        machine.state().await?,
        machine.operation_mode().await?,
    );
    let energy = || {
        let energy = Measurement::AcActiveEnergyTotalImportHp;
        machine.measurement(Resource::Electricity, "Main", energy)
    };
    let energy_before = energy().await?;

    // Listen before submitting, so that no event is missed.
    let mut events = machine.job_events().await?;
    let id = format!("job-{}", std::process::id());
    let mut order = JobOrder::new(&id);
    order.description = Some(vec![LocalizedText::new("en", "Five parts")]);
    order.job_order_parameters = Some(vec![Parameter::new("RunsPlanned", 5)]);
    let status = machine
        .submit(OrderCommand::StoreAndStart, &order, &[])
        .await?;
    println!("{id} submitted: {status}");
    if !status.is_success() {
        return Err(status.into());
    }

    let mut paused = false;
    let response = 'job: loop {
        for record in events.next().await?.events {
            let event = record.event;
            if event.job_order.job_order_id != id {
                continue;
            }
            let texts: Vec<_> = event
                .job_state
                .iter()
                .map(|s| &*s.state_text.text)
                .collect();
            println!("{id}: {}", texts.join(", "));
            match State::job_state(&event.job_state) {
                Some(JobState::Running) if !paused => {
                    paused = true;
                    let pressure = machine.process_value("Pressure").await?;
                    let unit = &pressure.unit.display_name.text;
                    println!(
                        "  pressure: {:?} {unit}, {:?}",
                        pressure.value, pressure.status
                    );
                    let reason = [LocalizedText::new("en", "Checking the first part")];
                    let status = machine.control(ControlCommand::Pause, &id, &reason).await?;
                    println!("  pause: {status}");
                }
                Some(JobState::Interrupted) => {
                    let status = machine.control(ControlCommand::Resume, &id, &[]).await?;
                    println!("  resume: {status}");
                }
                Some(JobState::Ended | JobState::Aborted) => break 'job event.job_response,
                _ => {}
            }
        }
    };
    let response = response.ok_or("the job has no response")?;
    for data in response.job_response_data.iter().flatten() {
        println!("  {} = {}", data.id, data.value.value());
    }
    println!("  energy: {:.3} Wh", energy().await? - energy_before);

    let query = ResultQuery {
        filter: ContentFilter::field("JobId", FilterOperator::Equals, &*id),
        ..ResultQuery::default()
    };
    let found = machine.find_results(&query).await?;
    for result_id in &found.result_ids {
        let answer = machine.result(result_id, 10_000).await?;
        let result = answer.result.ok_or("the result is gone")?;
        println!("  {result_id}: {}", result.result_content[0].value());
        machine.release_result(answer.handle).await?;
    }
    machine.release_result(found.handle).await?;
    let acknowledged = machine.acknowledge_results(&found.result_ids).await?;
    println!("results acknowledged: {}", acknowledged.error == 0);
    println!(
        "cleared: {}",
        machine.control(ControlCommand::Clear, &id, &[]).await?
    );
    Ok(())
}
