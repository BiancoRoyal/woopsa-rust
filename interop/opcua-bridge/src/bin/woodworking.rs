//! Lets an OPC UA machine work off the job orders of the example `woodworking`.
//!
//! ```text
//! woodworking http://127.0.0.1:8081/woopsa orders.jsonl
//! ```
//!
//! The machine is the OPC UA server in `interop/opcua-machinery-server` behind
//! the bridge. It writes the orders that it received into the file, in the JSON
//! of the official .NET SDK. So every order is compared twice: as it comes back
//! through the bridge, and as somebody else's implementation understood it.

#[path = "../../../../examples/woodworking/orders.rs"]
#[allow(dead_code)]
mod orders;

use std::collections::HashSet;
use std::time::Duration;

use serde_json::Value;
use woopsa::client::WoopsaClient;
use woopsa::machinery::{
    ControlCommand, Encoding, JobState, MachineClient, OrderCommand, ReturnStatus, State,
};

type Error = Box<dyn std::error::Error + Send + Sync>;

fn differences(path: &str, one: &Value, two: &Value, found: &mut Vec<String>) {
    match (one, two) {
        (Value::Object(a), Value::Object(b)) => {
            let names: HashSet<&String> = a.keys().chain(b.keys()).collect();
            for name in names {
                let field = |map: &serde_json::Map<String, Value>| map.get(name).cloned();
                let (a, b) = (field(a), field(b));
                match (a, b) {
                    (Some(a), Some(b)) => differences(&format!("{path}.{name}"), &a, &b, found),
                    (a, b) => found.push(format!("{path}.{name}: {a:?} became {b:?}")),
                }
            }
        }
        (Value::Array(a), Value::Array(b)) if a.len() == b.len() => {
            for (index, (a, b)) in a.iter().zip(b).enumerate() {
                differences(&format!("{path}[{index}]"), a, b, found);
            }
        }
        (Value::Number(a), Value::Number(b)) if a.as_f64() == b.as_f64() => {}
        _ if one == two => {}
        _ => found.push(format!("{path}: {one} became {two}")),
    }
}

/// Number of differences, which it prints.
fn compare(what: &str, id: &str, sent: &Value, received: &Value) -> usize {
    let mut found = Vec::new();
    differences("", sent, received, &mut found);
    for difference in found.iter().take(10) {
        println!("DIFFERENT: {id} {what}{difference}");
    }
    found.len()
}

async fn run(url: &str, file: &str) -> Result<(), Error> {
    let client = WoopsaClient::new(url)?;
    let machine = MachineClient::new(&client, "Machines/Press");
    let sent = orders::all();
    let mut different = 0;
    for order in &sent {
        let status = machine.submit(OrderCommand::Store, order, &[]).await?;
        if status != ReturnStatus::SUCCESS {
            return Err(format!("Store {}: {status}", order.job_order_id).into());
        }
    }
    let listed = machine.job_orders().await?;
    for order in &sent {
        let id = &order.job_order_id;
        let stored = listed.iter().find(|job| &job.job_order.job_order_id == id);
        let stored = stored.ok_or_else(|| format!("{id} is not in the list"))?;
        let stored = stored.job_order.to_json();
        different += compare("from the bridge ", id, &order.to_json(), &stored);
    }
    for order in &sent {
        let id = &order.job_order_id;
        let status = machine.control(ControlCommand::Start, id, &[]).await?;
        if status != ReturnStatus::SUCCESS {
            return Err(format!("Start {id}: {status}").into());
        }
    }
    let mut stopped = false;
    loop {
        let states: Vec<_> = (machine.job_orders().await?.into_iter())
            .map(|job| (job.job_order.job_order_id, State::job_state(&job.state)))
            .collect();
        let is = |state| move |(_, now): &&(String, Option<JobState>)| *now == Some(state);
        let endless = states.iter().filter(is(JobState::Running));
        if !stopped && endless.into_iter().any(|(id, _)| id == "Veneer") {
            let status = machine.control(ControlCommand::Stop, "Veneer", &[]).await?;
            if status != ReturnStatus::SUCCESS {
                return Err(format!("Stop Veneer: {status}").into());
            }
            stopped = true;
        }
        if states.iter().filter(is(JobState::Ended)).count() == sent.len() {
            break;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }

    let received = std::fs::read_to_string(file)?;
    let received: Vec<Value> = (received.lines())
        .map(serde_json::from_str)
        .collect::<Result<_, _>>()?;
    println!("{:<14} {:>9}  received by the .NET SDK", "job", "bytes");
    for order in &sent {
        let id = &order.job_order_id;
        let line = received
            .iter()
            .find(|line| line["JobOrder"]["JobOrderID"] == **id);
        let line = line.ok_or_else(|| format!("{id} was not received"))?;
        let order = order.to_json();
        let count = compare("in .NET ", id, &order, &line["JobOrder"]);
        println!(
            "{id:<14} {:>9}  {count} differences",
            order.to_string().len()
        );
        different += count;
    }
    if different > 0 {
        return Err(format!("{different} differences").into());
    }
    println!("ALL OK");
    Ok(())
}

#[tokio::main]
async fn main() -> Result<(), Error> {
    let arguments: Vec<String> = std::env::args().skip(1).collect();
    let [url, file] = &arguments[..] else {
        return Err("usage: woodworking <url> <orders.jsonl>".into());
    };
    let limit = Duration::from_secs(120);
    let done = tokio::time::timeout(limit, run(url, file)).await;
    done.map_err(|_| "this takes too long")?
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Every value of every order, changed or left out one at a time.
    fn damaged(value: &Value) -> Vec<Value> {
        let mut all = Vec::new();
        match value {
            Value::Object(map) => {
                for (name, inner) in map {
                    let mut without = map.clone();
                    without.remove(name);
                    all.push(without.into());
                    for inner in damaged(inner) {
                        let mut changed = map.clone();
                        changed.insert(name.clone(), inner);
                        all.push(changed.into());
                    }
                }
            }
            Value::Array(items) => {
                if !items.is_empty() {
                    all.push(items[1..].into());
                }
                for (index, item) in items.iter().enumerate() {
                    for item in damaged(item) {
                        let mut changed = items.clone();
                        changed[index] = item;
                        all.push(changed.into());
                    }
                }
            }
            Value::Number(number) => {
                all.push(
                    number
                        .as_f64()
                        .map_or(Value::Null, |n| (n + 1.0).into()),
                );
            }
            Value::String(text) => all.push(format!("{text}!").into()),
            Value::Bool(value) => all.push((!value).into()),
            Value::Null => all.push(0.into()),
        }
        all
    }

    #[test]
    fn no_damage_stays_unnoticed() {
        let mut count = 0;
        // The log house repeats one structure 400 times.
        for order in orders::all()
            .iter()
            .filter(|o| o.job_order_id != "LogHouse")
        {
            let sent = order.to_json();
            let found = |received: &Value| {
                let mut found = Vec::new();
                differences("", &sent, received, &mut found);
                found.len()
            };
            assert_eq!(found(&sent), 0);
            for received in damaged(&sent) {
                assert_ne!(found(&received), 0, "{received}");
                count += 1;
            }
        }
        assert!(count > 500, "{count}");
        println!("{count} damaged orders noticed");
    }
}
