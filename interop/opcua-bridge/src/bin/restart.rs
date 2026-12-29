//! Kills and freezes the OPC UA server behind a bridge, lets it continue and
//! checks what a WOOPSA client notices: errors instead of old values, then a working machine
//! and the information that events may be missing.
//!
//! ```text
//! restart http://127.0.0.1:8081/woopsa <command that starts the OPC UA server>
//! ```

use std::process::{Child, Command, Stdio};
use std::time::{Duration, Instant};

use woopsa::client::WoopsaClient;
use woopsa::machinery::{
    ControlCommand, EventStream, JobEvent, JobOrder, JobState, MachineClient, OrderCommand, State,
};

type Error = Box<dyn std::error::Error + Send + Sync>;

struct Server(Child);

impl Drop for Server {
    fn drop(&mut self) {
        _ = self.0.kill();
        _ = self.0.wait();
    }
}

fn start(command: &[String]) -> Result<Server, Error> {
    let (program, arguments) = command.split_first().ok_or("no command")?;
    let mut command = Command::new(program);
    Ok(Server(
        command.args(arguments).stdout(Stdio::null()).spawn()?,
    ))
}

fn signal(server: &Server, signal: &str) -> Result<(), Error> {
    let status = Command::new("kill")
        .args([signal, &server.0.id().to_string()])
        .status()?;
    if status.success() {
        Ok(())
    } else {
        Err("kill has failed".into())
    }
}

/// Waits until the machine can (or cannot) be read.
async fn wait_until(machine: &MachineClient, works: bool) -> Result<Duration, Error> {
    let begin = Instant::now();
    while begin.elapsed() < Duration::from_secs(30) {
        let state = machine.state().await;
        let orders = machine.job_orders().await;
        let pressure = machine.process_value("Pressure").await;
        let known = pressure
            .as_ref()
            .is_ok_and(|pressure| pressure.value.is_some());
        let reachable = [state.is_ok(), orders.is_ok(), known];
        if reachable == [works; 3] {
            return Ok(begin.elapsed());
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    Err(format!(
        "after 30 s the machine is still {}",
        if works { "gone" } else { "there" }
    )
    .into())
}

/// Executes a job and returns whether events were reported as lost.
async fn execute(
    machine: &MachineClient,
    events: &mut EventStream<JobEvent>,
    id: &str,
) -> Result<bool, Error> {
    let status = machine
        .submit(OrderCommand::StoreAndStart, &JobOrder::new(id), &[])
        .await?;
    if !status.is_success() {
        return Err(format!("{id} is refused: {status}").into());
    }
    let mut lost = false;
    loop {
        let page = events.next().await?;
        lost |= page.lost;
        let ended = page.events.iter().any(|record| {
            record.event.job_order.job_order_id == id
                && State::job_state(&record.event.job_state) == Some(JobState::Ended)
        });
        if ended {
            let status = machine.control(ControlCommand::Clear, id, &[]).await?;
            if !status.is_success() {
                return Err(format!("{id} cannot be cleared: {status}").into());
            }
            return Ok(lost);
        }
    }
}

async fn run(url: &str, command: &[String]) -> Result<(), Error> {
    let client = WoopsaClient::new(url)?;
    let machine = MachineClient::new(&client, "Machines/Press");
    let mut server = start(command)?;
    println!(
        "machine works after {:?}",
        wait_until(&machine, true).await?
    );
    let mut events = machine.job_events().await?;
    if execute(&machine, &mut events, "before").await? {
        return Err("events are lost without a reason".into());
    }
    for round in 1..=2 {
        drop(server);
        println!(
            "{round}. errors {:?} after the end",
            wait_until(&machine, false).await?
        );
        server = start(command)?;
        println!(
            "{round}. works again after {:?}",
            wait_until(&machine, true).await?
        );
        if !execute(&machine, &mut events, &format!("after-{round}")).await? {
            return Err("nobody tells that events may be lost".into());
        }
        println!("{round}. job executed, loss reported");
    }
    // A frozen server keeps its connections.
    signal(&server, "-STOP")?;
    println!(
        "frozen: errors after {:?}",
        wait_until(&machine, false).await?
    );
    signal(&server, "-CONT")?;
    println!(
        "frozen: works again after {:?}",
        wait_until(&machine, true).await?
    );
    if !execute(&machine, &mut events, "after-freezing").await? {
        return Err("nobody tells that events may be lost".into());
    }
    drop(server);
    Ok(())
}

#[tokio::main]
async fn main() -> Result<(), Error> {
    let mut arguments = std::env::args().skip(1);
    let url = arguments.next().ok_or("usage: restart <url> <command …>")?;
    let command: Vec<String> = arguments.collect();
    tokio::time::timeout(Duration::from_secs(90), run(&url, &command)).await??;
    println!("ALL OK");
    Ok(())
}
