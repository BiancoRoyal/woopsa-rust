//! Provides the machines of an OPC UA server as WOOPSA machines.
//!
//! ```text
//! opcua-bridge opc.tcp://machine:4840 127.0.0.1:8080
//! ```
//!
//! For comparing both protocols: the connection to the OPC UA server is not
//! encrypted and has no user, so use it in a trusted network only.

mod bridge;
mod convert;
mod feed;
mod link;
mod loader;

use std::sync::Arc;
use std::time::Duration;

use bridge::{Bridged, Connection};
use link::{Error, Link};
use opcua::types::{NodeClass, NodeId, StatusCode, VariableId};
use tokio::sync::Notify;
use tokio::task::JoinHandle;
use woopsa::WoopsaObject;
use woopsa::machinery::machines;

async fn open(url: &str) -> Result<(Arc<Link>, JoinHandle<StatusCode>), Error> {
    let opened = tokio::time::timeout(Duration::from_secs(60), Link::open(url));
    let (link, task) = opened.await.map_err(|_| "the server is too slow")??;
    Ok((Arc::new(link), task))
}

/// Tries until it succeeds: machines are switched off and on again.
async fn connect(url: &str) -> (Arc<Link>, JoinHandle<StatusCode>) {
    let mut reported = String::new();
    loop {
        match open(url).await {
            Ok(connected) => return connected,
            Err(error) => {
                let error = error.to_string();
                if error != reported {
                    eprintln!("No connection to {url}: {error}");
                    reported = error;
                }
            }
        }
        tokio::time::sleep(Duration::from_secs(1)).await;
    }
}

#[tokio::main]
async fn main() -> Result<(), Error> {
    let mut arguments = std::env::args().skip(1);
    let (Some(url), Some(address), None) = (arguments.next(), arguments.next(), arguments.next())
    else {
        return Err("usage: opcua-bridge <OPC UA url> <address for WOOPSA>".into());
    };
    let address = address.parse()?;

    let (link, task) = connect(&url).await;
    let connection = Arc::new(Connection::new(Arc::clone(&link)));
    let mut names: Vec<&String> = (link.nodes.iter())
        .filter(|(path, node)| node.class == NodeClass::Object && !path.contains('/'))
        .map(|(path, _)| path)
        .collect();
    names.sort();
    let (mut found, mut bridged) = (Vec::new(), Vec::new());
    for name in names {
        match bridge::discover(&connection, &link, name).await {
            Ok((machine, state)) => {
                found.push(machine);
                bridged.push(state);
            }
            Err(error) => eprintln!("{name} is left out: {error}"),
        }
    }
    if found.is_empty() {
        return Err("the server has no machine that can be used".into());
    }
    let bridged = Arc::new(bridged);
    let lost = Arc::new(Notify::new());
    feed::start(&link, &bridged, &lost).await?;
    tokio::spawn(keep_connected(url, link, connection, bridged, lost, task));

    let mut root = WoopsaObject::root();
    root.add_item(Arc::new(machines(found)));
    println!("Machines at http://{address}/woopsa/meta/Machines");
    let served = woopsa::server::serve(root, address).await;
    served.map_err(|error| error.to_string())?;
    Ok(())
}

/// Values that cannot be read any more are unknown, not what they were.
fn forget(bridged: &[Bridged]) {
    for feed in bridged.iter().flat_map(|machine| &machine.feeds) {
        (feed.update)(None);
    }
}

/// Returns when the server does not answer any more. A server or network that
/// hangs does not end the connection, and the last values would look current.
async fn silence(link: &Link) {
    let state = NodeId::from(VariableId::Server_ServerStatus_State);
    loop {
        tokio::time::sleep(Duration::from_secs(1)).await;
        let answer = tokio::time::timeout(Duration::from_secs(3), link.read(state.clone()));
        if !matches!(answer.await, Ok(Ok(_))) {
            return;
        }
    }
}

async fn keep_connected(
    url: String,
    mut link: Arc<Link>,
    connection: Arc<Connection>,
    bridged: Arc<Vec<Bridged>>,
    lost: Arc<Notify>,
    mut task: JoinHandle<StatusCode>,
) {
    loop {
        tokio::select! {
            status = &mut task => eprintln!("The connection has ended: {status:?}"),
            () = lost.notified() => task.abort(),
            () = silence(&link) => {
                eprintln!("The server does not answer");
                task.abort();
            }
        }
        connection.set(None);
        forget(&bridged);
        (link, task) = loop {
            let (link, task) = connect(&url).await;
            if let Err(error) = feed::start(&link, &bridged, &lost).await {
                eprintln!("The new connection is no use: {error}");
                task.abort();
                forget(&bridged);
                tokio::time::sleep(Duration::from_secs(1)).await;
                continue;
            }
            // Nobody knows what happened in the meantime.
            for machine in bridged.iter() {
                machine.jobs.iter().for_each(|jobs| jobs.events.mark_lost());
                machine
                    .results
                    .iter()
                    .for_each(|results| results.events.mark_lost());
            }
            connection.set(Some(Arc::clone(&link)));
            eprintln!("Connected again");
            break (link, task);
        };
    }
}
